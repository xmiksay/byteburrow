//! Server discovery for the Nextcloud app (ADR 0017 decision 2):
//! `GET /status.php` and the OCS `cloud/capabilities` and `cloud/user`
//! endpoints (v1 and v2), answered in JSON (`format=json` or an `Accept:
//! application/json`) or in OCS XML otherwise. The capability set is the
//! minimum the Android app parses: core poll interval, the WebDAV root and
//! big-file chunking (chunked upload v2).

use axum::{
    Json,
    extract::{Query, State},
    http::{HeaderMap, StatusCode, Uri, header},
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;

use super::auth::NcAuth;
use crate::web::AppState;

/// The Nextcloud version reported: one the current Android app supports.
const VERSION: (u64, u64, u64) = (30, 0, 0);

/// Product name shown by clients.
const PRODUCT: &str = "ByteBurrow";

/// `GET /status.php` — no auth; the first request the app sends.
pub async fn status() -> Json<Value> {
    let (major, minor, micro) = VERSION;
    Json(json!({
        "installed": true,
        "maintenance": false,
        "needsDbUpgrade": false,
        "version": format!("{major}.{minor}.{micro}.0"),
        "versionstring": format!("{major}.{minor}.{micro}"),
        "edition": "",
        "productname": PRODUCT,
        "extendedSupport": false,
    }))
}

/// `GET /ocs/{v1|v2}.php/cloud/capabilities` — public, as in Nextcloud.
/// (Static routes: an `{api}` capture would collide with the `/ocs/{*rest}`
/// 404 fallback.)
pub async fn capabilities(
    uri: Uri,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
) -> Response {
    let (major, minor, micro) = VERSION;
    let data = json!({
        "version": {
            "major": major,
            "minor": minor,
            "micro": micro,
            "string": format!("{major}.{minor}.{micro}"),
            "edition": "",
            "extendedSupport": false,
        },
        "capabilities": {
            "core": {
                "pollinterval": 60,
                "webdav-root": "remote.php/webdav",
            },
            "dav": { "chunking": "1.0" },
            "files": {
                "bigfilechunking": true,
                "chunked_upload": { "max_size": state.config.max_upload_bytes },
                "undelete": false,
                "versioning": false,
            },
        },
    });
    ocs(v1(&uri), &query, &headers, data)
}

/// `GET /ocs/{v1|v2}.php/cloud/user` — the authenticated user. The id is
/// the username: it is the `{user}` of the WebDAV URLs.
pub async fn user(
    auth: NcAuth,
    uri: Uri,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    let user = &auth.0.user;
    let data = json!({
        "enabled": user.enabled,
        "id": user.username,
        "display-name": user.name,
        "displayname": user.name,
        "email": null,
        "quota": { "free": -3, "used": 0, "total": -3, "relative": 0, "quota": -3 },
        "groups": [],
    });
    ocs(v1(&uri), &query, &headers, data)
}

/// `POST /index.php/core/wipe/check` — no remote wipe is ever requested.
pub async fn wipe_check() -> Response {
    (StatusCode::NOT_FOUND, Json(json!({}))).into_response()
}

/// `GET /index.php/204` — no auth; the app's connectivity check: anything
/// but an empty 204 reads as a captive portal and holds the uploads back.
pub async fn connectivity() -> StatusCode {
    StatusCode::NO_CONTENT
}

/// Any other `/ocs/…` route: an OCS "not found" (status code 998, HTTP
/// 404) the app parses, never the SPA's HTML.
pub async fn not_found(
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    let meta = json!({ "status": "failure", "statuscode": 998, "message": "Not found" });
    envelope(StatusCode::NOT_FOUND, meta, &query, &headers, json!([]))
}

/// Wrap `data` in the OCS envelope of API v1 (status code 100) or v2
/// (200) in the requested format.
fn ocs(v1: bool, query: &HashMap<String, String>, headers: &HeaderMap, data: Value) -> Response {
    let statuscode = if v1 { 100 } else { 200 };
    let meta = json!({ "status": "ok", "statuscode": statuscode, "message": "OK" });
    envelope(StatusCode::OK, meta, query, headers, data)
}

fn envelope(
    status: StatusCode,
    meta: Value,
    query: &HashMap<String, String>,
    headers: &HeaderMap,
    data: Value,
) -> Response {
    let body = json!({ "ocs": { "meta": meta, "data": data } });
    if wants_json(query, headers) {
        return (status, Json(body)).into_response();
    }
    let mut xml = String::from("<?xml version=\"1.0\"?>\n");
    write_xml(&mut xml, "ocs", &body["ocs"]);
    (
        status,
        [(header::CONTENT_TYPE, "text/xml; charset=UTF-8")],
        xml,
    )
        .into_response()
}

/// The request is to OCS API v1 (`/ocs/v1.php/…`), else v2.
fn v1(uri: &Uri) -> bool {
    uri.path().starts_with("/ocs/v1.php/")
}

fn wants_json(query: &HashMap<String, String>, headers: &HeaderMap) -> bool {
    match query.get("format").map(String::as_str) {
        Some("json") => true,
        Some(_) => false,
        None => headers
            .get(header::ACCEPT)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|a| a.contains("application/json")),
    }
}

/// OCS XML: an object is child elements, an array repeated `<element>`s,
/// `true` is `1`, `false` and `null` are empty.
fn write_xml(out: &mut String, name: &str, value: &Value) {
    out.push('<');
    out.push_str(name);
    out.push('>');
    match value {
        Value::Object(map) => {
            for (k, v) in map {
                write_xml(out, k, v);
            }
        }
        Value::Array(items) => {
            for v in items {
                write_xml(out, "element", v);
            }
        }
        Value::Bool(true) => out.push('1'),
        Value::Bool(false) | Value::Null => {}
        Value::Number(n) => out.push_str(&n.to_string()),
        Value::String(s) => out.push_str(&crate::web::dav::xml_escape(s)),
    }
    out.push_str("</");
    out.push_str(name);
    out.push('>');
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_follows_query_then_accept() {
        let mut q = HashMap::new();
        let mut h = HeaderMap::new();
        assert!(!wants_json(&q, &h));
        h.insert(header::ACCEPT, "application/json".parse().expect("value"));
        assert!(wants_json(&q, &h));
        q.insert("format".into(), "xml".into());
        assert!(!wants_json(&q, &h));
        q.insert("format".into(), "json".into());
        assert!(wants_json(&q, &HeaderMap::new()));
    }

    #[test]
    fn the_api_version_comes_from_the_path() {
        let uri = |s: &str| s.parse::<Uri>().expect("uri");
        assert!(v1(&uri("/ocs/v1.php/cloud/user?format=json")));
        assert!(!v1(&uri("/ocs/v2.php/cloud/user")));
    }

    #[test]
    fn xml_renders_objects_arrays_and_escapes() {
        let mut out = String::new();
        write_xml(
            &mut out,
            "ocs",
            &json!({"a": true, "b": [1, 2], "c": "x<y", "d": null}),
        );
        assert_eq!(
            out,
            "<ocs><a>1</a><b><element>1</element><element>2</element></b>\
             <c>x&lt;y</c><d></d></ocs>"
        );
    }
}
