//! The browsable index (ADR 0016 decisions 5–6): a plain server-rendered HTML
//! listing with relative links that works without JavaScript (Kodi, wget,
//! browsers), and file bytes for a file path. One renderer serves the storage
//! index `GET /api/storage/{id}/index[/{*path}]`, public share links
//! `GET /s/{token}/[{*path}]` (`share_public.rs`) and DAV collection GETs. The
//! page links the base stylesheet the SPA shares (`/base.css`); each row
//! shows its mini thumbnail (`/thumbnail/…`) or its type icon (`/icons/…`).
//!
//! Index auth: Basic with an **app password** or the web session cookie;
//! account-password Basic and Bearer session tokens are refused. The route is
//! GET-only, so a cookie never authorizes anything but reading.

use crate::auth::Auth;
use crate::entity::entry::EntryType;
use crate::storage::{DirectoryEntry, PathAccess, Storage, format_size};
use crate::web::content::{read_err, stat_response};
use crate::web::safe_path::Wildcard;
use crate::web::scope::Scope;
use crate::web::{ApiError, AppState, icons, internal, not_found_msg};
use axum::{
    extract::{OriginalUri, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::{Html, IntoResponse, Redirect, Response},
};
use percent_encoding::{AsciiSet, CONTROLS, utf8_percent_encode};
use std::sync::Arc;

/// Everything special in a URL path segment or an HTML attribute.
const SEGMENT: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'#')
    .add(b'%')
    .add(b'\'')
    .add(b'/')
    .add(b':')
    .add(b';')
    .add(b'<')
    .add(b'>')
    .add(b'?')
    .add(b'\\')
    .add(b'`')
    .add(b'{')
    .add(b'|')
    .add(b'}');

/// Percent-encode one path segment for a relative `href` (ASCII-only output,
/// safe inside a quoted attribute).
pub fn encode_segment(s: &str) -> String {
    utf8_percent_encode(s, SEGMENT).to_string()
}

/// [`encode_segment`] each segment of a `/`-separated path (a `Location`).
pub fn encode_path(path: &str) -> String {
    path.split('/')
        .map(encode_segment)
        .collect::<Vec<_>>()
        .join("/")
}

/// The HTML template environment (`directory_index.html` + its filters).
pub fn build_jinja() -> anyhow::Result<minijinja::Environment<'static>> {
    use anyhow::Context;

    let mut jinja = minijinja::Environment::new();
    jinja
        .add_template(
            "directory_index.html",
            include_str!("../../templates/directory_index.html"),
        )
        .context("compile directory_index template")?;
    jinja
        .add_template(
            "login_flow.html",
            include_str!("../../templates/login_flow.html"),
        )
        .context("compile login_flow template")?;
    jinja.add_filter("format_size", |bytes: i64| format_size(bytes));
    jinja.add_filter("segment", |s: String| encode_segment(&s));
    Ok(jinja)
}

#[derive(serde::Serialize)]
struct Row {
    name: String,
    is_dir: bool,
    size: i64,
    modified: String,
    /// `/thumbnail/{hash}/mini` when stored, else `/icons/{category}.svg`.
    image: String,
}

/// The small picture of a listing row: its mini thumbnail when stored,
/// otherwise its type icon.
fn row_image(e: &DirectoryEntry, is_dir: bool) -> String {
    match e.hash.as_ref().filter(|_| e.has_thumbnail) {
        Some(hash) => format!("/thumbnail/{}/mini", hex::encode(hash)),
        None => format!(
            "/icons/{}.svg",
            icons::category(e.content_type.as_deref(), is_dir)
        ),
    }
}

/// Render the listing of `entries` (directories first, then by name).
pub fn render_listing(
    jinja: &minijinja::Environment<'static>,
    title: &str,
    show_parent: bool,
    entries: &[DirectoryEntry],
) -> Result<Response, ApiError> {
    let mut rows: Vec<Row> = entries
        .iter()
        .map(|e| {
            let is_dir = e.entry_type == EntryType::Directory;
            Row {
                name: e.path.rsplit('/').next().unwrap_or(&e.path).to_string(),
                is_dir,
                size: e.size,
                modified: e.modified_at.format("%Y-%m-%d %H:%M").to_string(),
                image: row_image(e, is_dir),
            }
        })
        .collect();
    rows.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.cmp(&b.name)));
    let html = jinja
        .get_template("directory_index.html")
        .and_then(|t| {
            t.render(minijinja::context! {
                title,
                show_parent,
                entries => minijinja::value::Serde(&rows),
            })
        })
        .map_err(|e| internal(format!("render directory index: {e}")))?;
    Ok(Html(html).into_response())
}

/// Serve `client` (a path in `scope`) as a listing or as file bytes.
/// `uri_path` is the request's original, still percent-encoded path: a
/// directory requested without a trailing slash is redirected to one, so the
/// listing's relative links resolve.
pub async fn browse(
    state: &AppState,
    scope: &Scope,
    client: &str,
    uri_path: &str,
    method: &Method,
    headers: &HeaderMap,
) -> Result<Response, ApiError> {
    let (path, access) = scope.read_bounded(client, &state.db).await?;
    let stat = scope
        .storage
        .stat_stored(&state.db, &path)
        .await
        .map_err(read_err)?;
    match stat.kind {
        EntryType::Directory if !uri_path.ends_with('/') => {
            Ok(Redirect::permanent(&format!("{uri_path}/")).into_response())
        }
        EntryType::Directory => {
            let listed = scope
                .storage
                .list_visible(&path, &access)
                .await
                .map_err(read_err)?;
            let entries = scope.storage.with_rows(&state.db, &path, listed).await?;
            let client = scope.client_path(&path);
            let title = format!("Index of {}/{client}", scope.label());
            render_listing(&state.jinja, &title, !client.is_empty(), &entries)
        }
        EntryType::File => {
            stat_response(&scope.storage, &path, &stat, method, headers, false).await
        }
        _ => Err(not_found_msg("File not found")),
    }
}

/// Browsers, Kodi and wget read the index: an error becomes a plain-text
/// body with the same status instead of the JSON `ApiError` one.
pub fn plain_error(res: Response) -> Response {
    let status = res.status();
    if !(status.is_client_error() || status.is_server_error()) {
        return res;
    }
    // Keep the parts: headers (WWW-Authenticate, Retry-After, request id)
    // and extensions (the share rate limiter's token-miss marker).
    let (mut parts, _) = res.into_parts();
    let text = format!(
        "{} {}",
        status.as_u16(),
        status.canonical_reason().unwrap_or_default()
    );
    parts.headers.remove(header::CONTENT_LENGTH);
    parts.headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    Response::from_parts(parts, axum::body::Body::from(text))
}

/// Index auth (ADR 0016 decision 6): an `Authorization` header must carry an
/// app password; without one the caller came in on the session cookie.
fn require_index_auth(auth: &Auth, headers: &HeaderMap) -> Result<(), Response> {
    if headers.contains_key(header::AUTHORIZATION) && !auth.via_app_password {
        return Err((
            StatusCode::UNAUTHORIZED,
            [(
                header::WWW_AUTHENTICATE,
                HeaderValue::from_static("Basic realm=\"Cloud\""),
            )],
            "The index accepts an app password or the web session",
        )
            .into_response());
    }
    Ok(())
}

/// Browsable index of a storage path (HTML listing or file bytes)
/// GET /api/storage/{id}/index[/{*path}]
pub(crate) async fn storage_index_handler(
    scope: Scope,
    Wildcard(client): Wildcard,
    OriginalUri(uri): OriginalUri,
    State(state): State<Arc<AppState>>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    if let Some(auth) = scope.auth()
        && let Err(denied) = require_index_auth(auth, &headers)
    {
        return denied;
    }
    plain_error(
        browse(&state, &scope, &client, uri.path(), &method, &headers)
            .await
            .into_response(),
    )
}

/// The listing a DAV client gets when it GETs a collection.
pub async fn dav_listing(
    state: &AppState,
    storage: &Storage,
    path: &str,
    access: &PathAccess,
) -> Result<Response, ApiError> {
    let listed = storage.list_visible(path, access).await.map_err(read_err)?;
    let entries = storage.with_rows(&state.db, path, listed).await?;
    let title = format!("Index of {}/{path}", storage.model.name);
    render_listing(&state.jinja, &title, !path.is_empty(), &entries)
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn entry(path: &str, dir: bool) -> DirectoryEntry {
        DirectoryEntry {
            id: None,
            storage_id: Some(Uuid::from_u128(1)),
            user_id: Some(Uuid::from_u128(1)),
            group_id: Some(Uuid::from_u128(1)),
            parent_id: None,
            path: path.to_string(),
            hash: None,
            entry_type: if dir {
                EntryType::Directory
            } else {
                EntryType::File
            },
            notify: false,
            size: 2048,
            modified_at: chrono::Utc::now(),
            created_at: chrono::Utc::now(),
            content_type: crate::storage::display_type(
                None,
                path,
                if dir {
                    EntryType::Directory
                } else {
                    EntryType::File
                },
            ),
            has_thumbnail: false,
        }
    }

    async fn body(res: Response) -> String {
        let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .expect("body");
        String::from_utf8(bytes.to_vec()).expect("utf8")
    }

    #[test]
    fn segments_are_encoded_for_hrefs() {
        assert_eq!(encode_segment("a b#c?d%e"), "a%20b%23c%3Fd%25e");
        assert_eq!(encode_segment(r#"x"y'z/<>"#), "x%22y%27z%2F%3C%3E");
        assert_eq!(encode_segment("čaj.txt"), "%C4%8Daj.txt");
        assert_eq!(encode_path("a b/c#d/e:f"), "a%20b/c%23d/e%3Af");
    }

    #[tokio::test]
    async fn listing_links_are_relative_encoded_and_escaped() {
        let jinja = build_jinja().expect("jinja");
        let entries = [
            entry("docs/z dir", true),
            entry("docs/evil\" <b>#1?.txt", false),
            entry("docs/http:evil.example", false),
        ];
        let html =
            body(render_listing(&jinja, "Index of s/docs", true, &entries).expect("render")).await;
        assert!(html.contains("href=\"/base.css\""), "{html}");
        assert!(html.contains("<a href=\"../\">../</a>"), "{html}");
        assert!(html.contains("href=\"z%20dir/\""), "{html}");
        assert!(
            html.contains("href=\"evil%22%20%3Cb%3E%231%3F.txt\""),
            "{html}"
        );
        // A colon would make the relative href a URL scheme.
        assert!(html.contains("href=\"http%3Aevil.example\""), "{html}");
        assert!(!html.contains("<b>#1"), "link text is HTML-escaped: {html}");
        assert!(html.contains("2.0 KB"), "{html}");
        // Directories come first.
        assert!(html.find("z%20dir").expect("dir") < html.find("evil%22").expect("file"));
    }

    #[tokio::test]
    async fn rows_show_the_mini_thumbnail_or_the_type_icon() {
        let jinja = build_jinja().expect("jinja");
        let mut photo = entry("p/cat.jpg", false);
        photo.hash = Some(vec![0xab; 32]);
        photo.has_thumbnail = true;
        // Indexed rows: the type stored from their bytes.
        photo.content_type = Some("image/jpeg".into());
        let mut pending = entry("p/dog.jpg", false);
        pending.hash = Some(vec![0xcd; 32]);
        pending.content_type = Some("image/jpeg".into());
        let entries = [
            photo,
            pending,
            entry("p/notes.pdf", false),
            entry("p/sub", true),
        ];
        let html = body(render_listing(&jinja, "Index", false, &entries).expect("render")).await;
        let mini = format!("src=\"/thumbnail/{}/mini\"", "ab".repeat(32));
        assert!(html.contains(&mini), "{html}");
        assert!(
            !html.contains(&"cd".repeat(32)),
            "no thumbnail URL known to 404: {html}"
        );
        for icon in ["image", "pdf", "folder"] {
            assert!(
                html.contains(&format!("src=\"/icons/{icon}.svg\"")),
                "{icon}: {html}"
            );
        }
    }

    #[tokio::test]
    async fn errors_become_plain_text_with_the_same_status() {
        let res = plain_error(not_found_msg("File not found").into_response());
        assert_eq!(res.status(), StatusCode::NOT_FOUND);
        assert_eq!(
            res.headers()[header::CONTENT_TYPE],
            "text/plain; charset=utf-8"
        );
        assert_eq!(body(res).await, "404 Not Found");
        // Extensions survive (the share rate limiter reads one).
        let mut res = not_found_msg("x").into_response();
        res.extensions_mut().insert(7u8);
        assert_eq!(plain_error(res).extensions().get::<u8>(), Some(&7));
    }
}
