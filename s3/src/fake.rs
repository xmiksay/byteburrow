//! An in-process fake S3 server for tests (feature `fake`): `s3s` + `s3s-fs`
//! on a free local port, SigV4 checked against one access key. Shared by
//! this crate's contract suite and core's S3 backend suites.
//!
//! `s3s-fs` echoes `encoding-type=url` in a listing but sends the keys raw;
//! the wrapper encodes them as AWS does (space as `+`, everything but
//! `A-Za-z0-9-._~` and `/` percent-encoded), so the client's decoding is
//! exercised over HTTP like against a real server. Two more answers are
//! made AWS's: `s3s-fs` refuses an unknown multipart upload with 403
//! `AccessDenied` (its uploads are owned by an access key; the fake has only
//! one, so it can only mean the upload is gone), AWS with 404 `NoSuchUpload`;
//! and it accepts part number 0, which AWS refuses (400 `InvalidArgument`).
//! `s3s-fs` keeps a directory marker (`d/`) as a directory and answers a
//! `HEAD` of it 404; the wrapper answers it like AWS, as an empty object.
//! **Limitation**: it cannot tell a written marker from a directory
//! `s3s-fs` created implicitly as the parent of a nested object, so a
//! `HEAD d/` answers 200 for both, where AWS, MinIO and Garage answer 404
//! unless the marker was written. Core never relies on a marker `HEAD`
//! (the rows are the tree; recovery reads its destination record), and a
//! test that checks a marker must check one no object implies.
//! [`Faults`] lose answers on purpose (the client's retries) or refuse
//! reads of, or copies to, chosen keys.

use hyper_util::rt::{TokioExecutor, TokioIo};
use hyper_util::server::conn::auto::Builder as ConnBuilder;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use s3s::auth::SimpleAuth;
use s3s::dto::*;
use s3s::service::S3ServiceBuilder;
use s3s::{S3, S3Request, S3Response, S3Result};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

/// What AWS leaves unencoded in a `encoding-type=url` listing.
const KEY_SET: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~')
    .remove(b'/');

fn url_encode(key: &str) -> String {
    utf8_percent_encode(key, KEY_SET)
        .to_string()
        .replace("%20", "+")
}

/// Faults the fake injects.
#[derive(Debug, Default)]
pub struct Faults {
    /// This many `CompleteMultipartUpload`s take effect but answer 500, as
    /// when the answer was lost.
    pub lost_completions: AtomicU32,
    /// `GetObject`s of these keys answer 403 `AccessDenied` (not retried),
    /// as when an object cannot be read for now.
    pub failing_gets: Mutex<HashSet<String>>,
    /// `CopyObject`s *to* these keys answer 403 `AccessDenied` (not
    /// retried), as when a destination cannot be written for now.
    pub failing_copies: Mutex<HashSet<String>>,
}

impl Faults {
    fn get_fails(&self, key: &str) -> bool {
        self.failing_gets
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(key)
    }

    fn copy_fails(&self, key: &str) -> bool {
        self.failing_copies
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(key)
    }
}

/// AWS's answer for an upload `s3s-fs` refuses as not the caller's: with
/// one access key, the upload does not exist.
fn no_such_upload(e: s3s::S3Error) -> s3s::S3Error {
    match e.code() {
        s3s::S3ErrorCode::AccessDenied => {
            s3s::s3_error!(NoSuchUpload, "The specified upload does not exist.")
        }
        _ => e,
    }
}

/// `s3s-fs` (rooted at the path) with listings URL-encoded when asked,
/// markers answering `HEAD`, and [`Faults`].
struct UrlListing(s3s_fs::FileSystem, Arc<Faults>, PathBuf);

macro_rules! fake_s3 {
    ($($op:ident($input:ident) -> $output:ident;)*) => {
        #[async_trait::async_trait]
        impl S3 for UrlListing {
            $(
                async fn $op(&self, req: S3Request<$input>) -> S3Result<S3Response<$output>> {
                    self.0.$op(req).await
                }
            )*

            async fn list_objects_v2(
                &self,
                req: S3Request<ListObjectsV2Input>,
            ) -> S3Result<S3Response<ListObjectsV2Output>> {
                let encode = req
                    .input
                    .encoding_type
                    .as_ref()
                    .is_some_and(|e| e.as_str() == EncodingType::URL);
                let mut response = self.0.list_objects_v2(req).await?;
                if encode {
                    let out = &mut response.output;
                    for object in out.contents.iter_mut().flatten() {
                        object.key = object.key.as_deref().map(url_encode);
                    }
                    for prefix in out.common_prefixes.iter_mut().flatten() {
                        prefix.prefix = prefix.prefix.as_deref().map(url_encode);
                    }
                }
                Ok(response)
            }

            async fn get_object(
                &self,
                req: S3Request<GetObjectInput>,
            ) -> S3Result<S3Response<GetObjectOutput>> {
                if self.1.get_fails(&req.input.key) {
                    return Err(s3s::s3_error!(AccessDenied, "the read fails for now"));
                }
                self.0.get_object(req).await
            }

            async fn copy_object(
                &self,
                req: S3Request<CopyObjectInput>,
            ) -> S3Result<S3Response<CopyObjectOutput>> {
                if self.1.copy_fails(&req.input.key) {
                    return Err(s3s::s3_error!(AccessDenied, "the write fails for now"));
                }
                self.0.copy_object(req).await
            }

            async fn head_object(
                &self,
                req: S3Request<HeadObjectInput>,
            ) -> S3Result<S3Response<HeadObjectOutput>> {
                let marker = req
                    .input
                    .key
                    .ends_with('/')
                    .then(|| self.2.join(&req.input.bucket).join(&req.input.key));
                match self.0.head_object(req).await {
                    Err(e) if *e.code() == s3s::S3ErrorCode::NoSuchKey => {
                        let modified = marker
                            .and_then(|m| std::fs::metadata(m).ok())
                            .filter(|m| m.is_dir())
                            .and_then(|m| m.modified().ok())
                            .ok_or(e)?;
                        Ok(S3Response::new(HeadObjectOutput {
                            content_length: Some(0),
                            last_modified: Some(Timestamp::from(modified)),
                            ..Default::default()
                        }))
                    }
                    other => other,
                }
            }

            async fn upload_part(
                &self,
                req: S3Request<UploadPartInput>,
            ) -> S3Result<S3Response<UploadPartOutput>> {
                if req.input.part_number < 1 {
                    return Err(s3s::s3_error!(
                        InvalidArgument,
                        "Part number must be an integer between 1 and 10000, inclusive"
                    ));
                }
                self.0.upload_part(req).await.map_err(no_such_upload)
            }

            async fn upload_part_copy(
                &self,
                req: S3Request<UploadPartCopyInput>,
            ) -> S3Result<S3Response<UploadPartCopyOutput>> {
                self.0.upload_part_copy(req).await.map_err(no_such_upload)
            }

            async fn abort_multipart_upload(
                &self,
                req: S3Request<AbortMultipartUploadInput>,
            ) -> S3Result<S3Response<AbortMultipartUploadOutput>> {
                self.0.abort_multipart_upload(req).await.map_err(no_such_upload)
            }

            async fn complete_multipart_upload(
                &self,
                req: S3Request<CompleteMultipartUploadInput>,
            ) -> S3Result<S3Response<CompleteMultipartUploadOutput>> {
                let response = self
                    .0
                    .complete_multipart_upload(req)
                    .await
                    .map_err(no_such_upload)?;
                let lost = &self.1.lost_completions;
                if lost
                    .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
                    .is_ok()
                {
                    return Err(s3s::s3_error!(InternalError, "the answer was lost"));
                }
                Ok(response)
            }
        }
    };
}

fake_s3! {
    head_bucket(HeadBucketInput) -> HeadBucketOutput;
    put_object(PutObjectInput) -> PutObjectOutput;
    delete_object(DeleteObjectInput) -> DeleteObjectOutput;
    delete_objects(DeleteObjectsInput) -> DeleteObjectsOutput;
    create_multipart_upload(CreateMultipartUploadInput) -> CreateMultipartUploadOutput;
}

/// Serve the buckets under `root` (one directory each) on a free local
/// port; returns the endpoint and the server task (abort it to stop).
pub async fn serve(
    root: &Path,
    access_key: &str,
    secret_key: &str,
) -> (String, tokio::task::JoinHandle<()>) {
    serve_with(root, access_key, secret_key, Arc::default()).await
}

/// [`serve`] with `faults`.
pub async fn serve_with(
    root: &Path,
    access_key: &str,
    secret_key: &str,
    faults: Arc<Faults>,
) -> (String, tokio::task::JoinHandle<()>) {
    let fs = s3s_fs::FileSystem::new(root).expect("s3s-fs root");
    let mut builder = S3ServiceBuilder::new(UrlListing(fs, faults, root.to_path_buf()));
    builder.set_auth(SimpleAuth::from_single(access_key, secret_key));
    let service = builder.build();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind fake S3");
    let addr = listener.local_addr().expect("fake S3 address");
    let server = tokio::spawn(async move {
        loop {
            let Ok((socket, _)) = listener.accept().await else {
                continue;
            };
            let service = service.clone();
            tokio::spawn(async move {
                let _ = ConnBuilder::new(TokioExecutor::new())
                    .serve_connection(TokioIo::new(socket), service)
                    .await;
            });
        }
    });
    (format!("http://{addr}"), server)
}

#[cfg(test)]
mod tests {
    #[test]
    fn listing_keys_are_encoded_like_aws() {
        assert_eq!(super::url_encode("a b/c+d%e~f.g"), "a+b/c%2Bd%25e~f.g");
        assert_eq!(super::url_encode("x\ty "), "x%09y+");
    }
}
