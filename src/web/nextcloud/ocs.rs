//! Server discovery for the Nextcloud app (ADR 0017 decision 2):
//! `GET /status.php` and the OCS `cloud/capabilities` and `cloud/user`
//! endpoints (v1 and v2), answered in JSON (`format=json` or an `Accept:
//! application/json`) or in OCS XML otherwise. The capability set is the
//! minimum the Android app parses: core poll interval, the WebDAV root and
//! big-file chunking (chunked upload v2).

use axum::{
    Json,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode, header},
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
pub async fn capabilities(
    Path(api): Path<String>,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
    State(state): State<Arc<AppState>>,
) -> Response {
    if !known_api(&api) {
        return StatusCode::NOT_FOUND.into_response();
    }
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
    ocs(&api, &query, &headers, data)
}

/// `GET /ocs/{v1|v2}.php/cloud/user` — the authenticated user. The id is
/// the username: it is the `{user}` of the WebDAV URLs.
pub async fn user(
    auth: NcAuth,
    Path(api): Path<String>,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    if !known_api(&api) {
        return StatusCode::NOT_FOUND.into_response();
    }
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
    ocs(&api, &query, &headers, data)
}

/// `POST /index.php/core/wipe/check` — no remote wipe is ever requested.
pub async fn wipe_check() -> Response {
    (StatusCode::NOT_FOUND, Json(json!({}))).into_response()
}

/// Wrap `data` in the OCS envelope of API `v1.php`/`v2.php` (status code
/// 100 / 200) in the requested format.
fn ocs(api: &str, query: &HashMap<String, String>, headers: &HeaderMap, data: Value) -> Response {
    let statuscode = if api == "v1.php" { 100 } else { 200 };
    let body = json!({
        "ocs": {
            "meta": { "status": "ok", "statuscode": statuscode, "message": "OK" },
            "data": data,
        }
    });
    if wants_json(query, headers) {
        return Json(body).into_response();
    }
    let mut xml = String::from("<?xml version=\"1.0\"?>\n");
    write_xml(&mut xml, "ocs", &body["ocs"]);
    ([(header::CONTENT_TYPE, "text/xml; charset=UTF-8")], xml).into_response()
}

/// The `{api}` segment: `v1.php` or `v2.php`.
fn known_api(api: &str) -> bool {
    matches!(api, "v1.php" | "v2.php")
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
