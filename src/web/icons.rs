//! File-type icons (#119): Lucide SVGs (ISC, `frontend/public/icons/LICENSE`)
//! embedded at compile time and served at `/icons/{category}.svg`, plus the
//! content-type → category mapping the server-rendered index uses (the SPA
//! has its twin in `frontend/src/utils/file.ts`; both tests read
//! `frontend/src/utils/fileCategory.cases.json`). The SVGs stroke with
//! `currentColor`.

use axum::{
    extract::Path,
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use rust_embed::Embed;

/// The icons live in the SPA's `public/` folder, so the Vite dev server and
/// the SPA build serve the same files; embedded on their own (not through
/// `frontend/dist`), they exist in every build, tests included.
#[derive(Embed)]
#[folder = "frontend/public/icons"]
struct Icons;

/// Every icon category (`/icons/{category}.svg`).
pub const CATEGORIES: [&str; 10] = [
    "image", "video", "audio", "pdf", "text", "archive", "document", "model", "file", "folder",
];

/// The icon category of a file of `content_type` (or of a directory).
pub fn category(content_type: Option<&str>, is_dir: bool) -> &'static str {
    if is_dir {
        return "folder";
    }
    let Some(ct) = content_type else {
        return "file";
    };
    let (kind, sub) = ct.split_once('/').unwrap_or((ct, ""));
    match kind {
        "image" => "image",
        "video" => "video",
        "audio" => "audio",
        "text" => "text",
        // 3D models (#124: STL; `model/*` is the IANA top-level type).
        "model" => "model",
        _ if sub == "pdf" => "pdf",
        _ if ARCHIVES.contains(&sub) => "archive",
        _ if sub.starts_with("vnd.openxmlformats-officedocument")
            || sub.starts_with("vnd.oasis.opendocument")
            || DOCUMENTS.contains(&sub) =>
        {
            "document"
        }
        _ if TEXT.contains(&sub) || sub.ends_with("+xml") || sub.ends_with("+json") => "text",
        _ => "file",
    }
}

const ARCHIVES: [&str; 9] = [
    "zip",
    "gzip",
    "x-tar",
    "x-bzip2",
    "x-xz",
    "x-7z-compressed",
    "vnd.rar",
    "zstd",
    "x-zstd",
];
const DOCUMENTS: [&str; 4] = ["msword", "vnd.ms-excel", "vnd.ms-powerpoint", "rtf"];
const TEXT: [&str; 8] = [
    "json",
    "xml",
    "javascript",
    "x-sh",
    "toml",
    "yaml",
    "x-yaml",
    "sql",
];

/// `GET /icons/{name}`: one embedded icon, `image/svg+xml`, cached for a
/// day (the set changes only with a release); anything else is a 404.
pub(super) async fn icon_handler(Path(name): Path<String>) -> Response {
    let known = name
        .strip_suffix(".svg")
        .is_some_and(|stem| CATEGORIES.contains(&stem));
    match Icons::get(&name).filter(|_| known) {
        Some(file) => (
            [
                (
                    header::CONTENT_TYPE,
                    HeaderValue::from_static("image/svg+xml"),
                ),
                (
                    header::CACHE_CONTROL,
                    HeaderValue::from_static("public, max-age=86400"),
                ),
            ],
            file.data.into_owned(),
        )
            .into_response(),
        None => (StatusCode::NOT_FOUND, "Not Found").into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_category_has_an_embedded_currentcolor_icon() {
        for cat in CATEGORIES {
            let file = Icons::get(&format!("{cat}.svg")).unwrap_or_else(|| panic!("{cat}.svg"));
            let svg = std::str::from_utf8(&file.data).expect("utf8");
            assert!(svg.contains("stroke=\"currentColor\""), "{cat}");
        }
    }

    /// The case table the SPA's `fileCategory` test reads too, so the two
    /// mappings cannot drift apart unnoticed.
    #[test]
    fn content_types_map_to_categories() {
        let cases: Vec<(Option<String>, String)> = serde_json::from_str(include_str!(
            "../../frontend/src/utils/fileCategory.cases.json"
        ))
        .expect("case table");
        assert!(!cases.is_empty());
        for (ct, want) in &cases {
            assert_eq!(category(ct.as_deref(), false), want, "{ct:?}");
            assert!(CATEGORIES.contains(&want.as_str()), "{want}");
        }
        assert_eq!(category(Some("image/png"), true), "folder");
    }
}
