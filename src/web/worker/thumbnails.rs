//! A `thumbnails` result (#119): one `multipart/form-data` POST with an
//! `image/webp` part per size, read with every limit applied while it
//! streams in — nothing is written until the whole body checked out.

use axum::extract::Multipart;
use axum::extract::multipart::MultipartError;
use axum::http::StatusCode;
use byteburrow_worker::api::{MAX_THUMBNAIL_BYTES, THUMBNAIL_CONTENT_TYPE, is_webp};

use crate::storage::thumbnail::{SIZES, parse_size};
use crate::web::{ApiError, bad_request};

/// Body limit of the result route: every size at its cap plus the
/// multipart framing (a JSON metadata result is far smaller).
pub(super) const RESULT_BODY_LIMIT: usize = SIZES.len() * MAX_THUMBNAIL_BYTES + 64 * 1024;

/// The renditions of `multipart`: exactly one part per [`SIZES`] name, each
/// `image/webp`, at most [`MAX_THUMBNAIL_BYTES`] and starting with the WebP
/// signature. A part over the cap is refused as soon as it crosses it.
pub(super) async fn read_parts(
    mut multipart: Multipart,
) -> Result<Vec<(&'static str, Vec<u8>)>, ApiError> {
    let mut parts: Vec<(&'static str, Vec<u8>)> = Vec::new();
    while let Some(mut field) = multipart.next_field().await.map_err(body_err)? {
        let name = field
            .name()
            .and_then(parse_size)
            .ok_or_else(|| bad_request("Unknown thumbnail size"))?;
        if parts.iter().any(|(n, _)| *n == name) {
            return Err(bad_request(format!("Thumbnail size {name} sent twice")));
        }
        if field.content_type() != Some(THUMBNAIL_CONTENT_TYPE) {
            return Err(bad_request(format!(
                "Thumbnail {name} is not {THUMBNAIL_CONTENT_TYPE}"
            )));
        }
        let mut data = Vec::new();
        while let Some(chunk) = field.chunk().await.map_err(body_err)? {
            if data.len() + chunk.len() > MAX_THUMBNAIL_BYTES {
                return Err(ApiError::TooLarge {
                    msg: format!("Thumbnail {name} exceeds {MAX_THUMBNAIL_BYTES} bytes"),
                });
            }
            data.extend_from_slice(&chunk);
        }
        if !is_webp(&data) {
            return Err(bad_request(format!("Thumbnail {name} is not a WebP image")));
        }
        parts.push((name, data));
    }
    if let Some(missing) = SIZES.iter().find(|s| !parts.iter().any(|(n, _)| n == *s)) {
        return Err(bad_request(format!("Thumbnail size {missing} is missing")));
    }
    Ok(parts)
}

/// Malformed framing is the worker's bug (400, permanent); a body that
/// failed to stream in (axum reports it as a 5xx) is a 500 the worker
/// retries, so a transient transport problem never fails the task for good.
fn body_err(e: MultipartError) -> ApiError {
    let status = e.status();
    if status == StatusCode::PAYLOAD_TOO_LARGE {
        ApiError::TooLarge {
            msg: "Result body too large".into(),
        }
    } else if status.is_server_error() {
        ApiError::Internal {
            msg: format!("Reading the result body failed: {}", e.body_text()),
        }
    } else {
        bad_request(format!("Invalid multipart body: {}", e.body_text()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::extract::FromRequest;
    use axum::http::Request;
    use byteburrow_worker::api::{multipart_content_type, thumbnail_multipart};

    const WEBP: &[u8] = b"RIFF\x04\0\0\0WEBPVP8 ";

    async fn read(parts: &[(&str, &[u8])]) -> Result<Vec<(&'static str, Vec<u8>)>, StatusCode> {
        read_body(
            &multipart_content_type("b0und"),
            thumbnail_multipart("b0und", parts),
        )
        .await
    }

    async fn read_body(
        content_type: &str,
        body: Vec<u8>,
    ) -> Result<Vec<(&'static str, Vec<u8>)>, StatusCode> {
        let req = Request::builder()
            .header("content-type", content_type)
            .body(Body::from(body))
            .expect("request");
        let multipart = Multipart::from_request(req, &()).await.expect("multipart");
        read_parts(multipart)
            .await
            .map_err(|e| axum::response::IntoResponse::into_response(e).status())
    }

    #[tokio::test]
    async fn every_size_as_webp_is_accepted() {
        let parts = read(&[("large", WEBP), ("mini", WEBP), ("small", WEBP)])
            .await
            .expect("valid");
        let names: Vec<_> = parts.iter().map(|(n, _)| *n).collect();
        assert_eq!(names, ["large", "mini", "small"]);
        assert!(parts.iter().all(|(_, d)| d == WEBP));
    }

    #[tokio::test]
    async fn bad_parts_are_refused() {
        let bad = StatusCode::BAD_REQUEST;
        assert_eq!(read(&[("mini", WEBP), ("small", WEBP)]).await, Err(bad));
        let dup = [
            ("mini", WEBP),
            ("mini", WEBP),
            ("small", WEBP),
            ("large", WEBP),
        ];
        assert_eq!(read(&dup).await, Err(bad));
        let unknown = [
            ("mini", WEBP),
            ("small", WEBP),
            ("large", WEBP),
            ("../x", WEBP),
        ];
        assert_eq!(read(&unknown).await, Err(bad));
        let png: &[u8] = b"\x89PNG\r\n\x1a\n0000";
        assert_eq!(
            read(&[("mini", png), ("small", WEBP), ("large", WEBP)]).await,
            Err(bad)
        );
        let jpeg_typed = thumbnail_multipart("b0und", &[("mini", WEBP)]);
        let jpeg_typed = String::from_utf8(jpeg_typed)
            .expect("utf8")
            .replace("image/webp", "image/jpeg");
        assert_eq!(
            read_body(&multipart_content_type("b0und"), jpeg_typed.into_bytes()).await,
            Err(bad)
        );
    }

    #[tokio::test]
    async fn a_body_that_fails_to_stream_is_retryable() {
        let head =
            String::from_utf8(thumbnail_multipart("b0und", &[("mini", WEBP)])).expect("utf8");
        let head = head[..head.len() / 2].to_string();
        let stream = futures_util::stream::iter([
            Ok::<_, std::io::Error>(axum::body::Bytes::from(head)),
            Err(std::io::Error::other("connection reset")),
        ]);
        let req = Request::builder()
            .header("content-type", multipart_content_type("b0und"))
            .body(Body::from_stream(stream))
            .expect("request");
        let multipart = Multipart::from_request(req, &()).await.expect("multipart");
        let status = match read_parts(multipart).await {
            Ok(_) => panic!("a cut body must fail"),
            Err(e) => axum::response::IntoResponse::into_response(e).status(),
        };
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    }

    #[tokio::test]
    async fn an_oversized_part_is_too_large() {
        let mut big = WEBP.to_vec();
        big.resize(MAX_THUMBNAIL_BYTES + 1, 0);
        assert_eq!(
            read(&[("mini", &big), ("small", WEBP), ("large", WEBP)]).await,
            Err(StatusCode::PAYLOAD_TOO_LARGE)
        );
    }
}
