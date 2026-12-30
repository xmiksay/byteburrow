//! An in-process fake S3 server for tests (feature `fake`): `s3s` + `s3s-fs`
//! on a free local port, SigV4 checked against one access key. Shared by
//! this crate's contract suite and core's S3 backend suites.
//!
//! `s3s-fs` echoes `encoding-type=url` in a listing but sends the keys raw;
//! the wrapper encodes them as AWS does (space as `+`, everything but
//! `A-Za-z0-9-._~` and `/` percent-encoded), so the client's decoding is
//! exercised over HTTP like against a real server.

use hyper_util::rt::{TokioExecutor, TokioIo};
use hyper_util::server::conn::auto::Builder as ConnBuilder;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use s3s::auth::SimpleAuth;
use s3s::dto::*;
use s3s::service::S3ServiceBuilder;
use s3s::{S3, S3Request, S3Response, S3Result};
use std::path::Path;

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

/// `s3s-fs` with listings URL-encoded when asked.
struct UrlListing(s3s_fs::FileSystem);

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
        }
    };
}

fake_s3! {
    head_bucket(HeadBucketInput) -> HeadBucketOutput;
    put_object(PutObjectInput) -> PutObjectOutput;
    get_object(GetObjectInput) -> GetObjectOutput;
    head_object(HeadObjectInput) -> HeadObjectOutput;
    delete_object(DeleteObjectInput) -> DeleteObjectOutput;
    delete_objects(DeleteObjectsInput) -> DeleteObjectsOutput;
    copy_object(CopyObjectInput) -> CopyObjectOutput;
    create_multipart_upload(CreateMultipartUploadInput) -> CreateMultipartUploadOutput;
    upload_part(UploadPartInput) -> UploadPartOutput;
    upload_part_copy(UploadPartCopyInput) -> UploadPartCopyOutput;
    complete_multipart_upload(CompleteMultipartUploadInput) -> CompleteMultipartUploadOutput;
    abort_multipart_upload(AbortMultipartUploadInput) -> AbortMultipartUploadOutput;
}

/// Serve the buckets under `root` (one directory each) on a free local
/// port; returns the endpoint and the server task (abort it to stop).
pub async fn serve(
    root: &Path,
    access_key: &str,
    secret_key: &str,
) -> (String, tokio::task::JoinHandle<()>) {
    let fs = s3s_fs::FileSystem::new(root).expect("s3s-fs root");
    let mut builder = S3ServiceBuilder::new(UrlListing(fs));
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
