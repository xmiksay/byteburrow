//! Request helpers for the Nextcloud-compatible surface (ADR 0017): the
//! requests the Nextcloud Android app sends, built the way it builds them.

use axum::body::Body;
use axum::http::Request;

/// The `User-Agent` the Android app sends (also the issued app password's
/// name).
pub const ANDROID_UA: &str = "Mozilla/5.0 (Android) Nextcloud-android/3.30.0";

/// The PROPFIND body of the app's folder listing (a subset of its
/// `getAllPropSet`, incl. properties ByteBurrow does not have).
pub const ANDROID_PROPFIND: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<d:propfind xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns" xmlns:nc="http://nextcloud.org/ns">
  <d:prop>
    <d:displayname/><d:getcontenttype/><d:resourcetype/><d:getcontentlength/>
    <d:getlastmodified/><d:getetag/><d:quota-used-bytes/><d:quota-available-bytes/>
    <oc:permissions/><oc:id/><oc:fileid/><oc:size/><oc:favorite/><oc:share-types/>
    <nc:has-preview/><nc:is-encrypted/><nc:rich-workspace/><oc:owner-id/>
  </d:prop>
</d:propfind>"#;

/// The PROPFIND body of the app's chunk listing (resume).
pub const CHUNKS_PROPFIND: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<d:propfind xmlns:d="DAV:"><d:prop><d:resourcetype/><d:getcontentlength/></d:prop></d:propfind>"#;

/// A request as the app sends it: `OCS-APIRequest`, its `User-Agent`, and
/// `auth` (a full `Authorization` value) when given.
pub fn nc_request(
    method: &str,
    uri: &str,
    auth: Option<&str>,
    headers: &[(&str, &str)],
    body: Body,
) -> Request<Body> {
    let mut req = Request::builder()
        .method(method)
        .uri(uri)
        .header("OCS-APIRequest", "true")
        .header("User-Agent", ANDROID_UA);
    if let Some(auth) = auth {
        req = req.header("Authorization", auth);
    }
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    req.body(body).expect("request")
}

/// The value of `name="nonce"` in a login page.
pub fn page_nonce(html: &str) -> String {
    let marker = "name=\"nonce\" value=\"";
    let start = html.find(marker).expect("nonce in page") + marker.len();
    let end = html[start..].find('"').expect("nonce end");
    html[start..start + end].to_string()
}

/// A URL-encoded form body.
pub fn form(fields: &[(&str, &str)]) -> Body {
    let mut s = form_urlencoded::Serializer::new(String::new());
    for (k, v) in fields {
        s.append_pair(k, v);
    }
    Body::from(s.finish())
}

/// The `entry` row at `path` of `storage_id`.
pub async fn entry_row(
    db: &sea_orm::DatabaseConnection,
    storage_id: uuid::Uuid,
    path: &str,
) -> Option<byteburrow::entity::entry::Model> {
    use byteburrow::entity::entry;
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
    entry::Entity::find()
        .filter(entry::Column::StorageId.eq(storage_id))
        .filter(entry::Column::Path.eq(path))
        .one(db)
        .await
        .expect("query entry")
}
