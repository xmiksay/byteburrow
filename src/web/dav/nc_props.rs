//! The `oc:` / `nc:` PROPFIND properties the Nextcloud Android app reads
//! (ADR 0017), reported only on the Nextcloud mount and only when asked for
//! by name. Everything else a client asks for is answered with a `404`
//! propstat by the caller.

use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::util::{DAV_NS, DavProp, NC_NS, OC_NS, PropFind};
use crate::storage::EntryStat;

/// Nextcloud's "unlimited" quota value.
const QUOTA_UNLIMITED: &str = "-3";

/// Suffix of `oc:id` (Nextcloud appends its instance id to the file id).
const INSTANCE_ID: &str = "ocbyteburrow";

/// A stable numeric id for `path` in `storage_id`: the clients parse
/// `oc:fileid` as an integer, while entry ids are UUIDs and a file may have
/// no row yet. 53 bits of SHA-256 — collisions are negligible at any
/// realistic library size and the value survives a JSON number. A rename
/// changes it, which the app treats as a new file.
pub fn file_id(storage_id: Uuid, path: &str) -> u64 {
    let mut hasher = Sha256::new();
    hasher.update(storage_id.as_bytes());
    hasher.update(path.trim_matches('/').as_bytes());
    let digest = hasher.finalize();
    let mut first = [0u8; 8];
    first.copy_from_slice(&digest[..8]);
    u64::from_be_bytes(first) >> 11
}

/// `oc:id` (also the `OC-FileId` header): the file id followed by an
/// instance id, as Nextcloud forms it.
pub fn oc_id(storage_id: Uuid, path: &str) -> String {
    format!("{:08}{INSTANCE_ID}", file_id(storage_id, path))
}

/// Nextcloud permission letters: `G` read, `D` delete, `N` rename, `V`
/// move, `W` write (file), `C`/`K` create file/folder. A mount point (a
/// top-level folder) can be written into but not deleted, renamed or moved;
/// sharing (`R`) is never offered.
pub fn permissions(is_collection: bool, writable: bool, mount_point: bool) -> &'static str {
    match (writable, is_collection, mount_point) {
        (false, _, _) => "G",
        (true, true, true) => "GCK",
        (true, true, false) => "GDNVCK",
        (true, false, true) => "GW",
        (true, false, false) => "GDNVW",
    }
}

/// What [`push`] needs to know about one resource.
pub struct NcResource<'a> {
    pub storage_id: Uuid,
    pub path: &'a str,
    pub stat: &'a EntryStat,
    pub is_collection: bool,
    pub permissions: &'a str,
}

/// Append the requested `oc:`/`nc:` (and quota) properties of `r`.
pub fn push(props: &mut Vec<DavProp>, pf: &PropFind, r: &NcResource<'_>) {
    let id = file_id(r.storage_id, r.path);
    if pf.wants_ns(OC_NS, "fileid") {
        props.push(DavProp::text("oc:fileid", id.to_string()));
    }
    if pf.wants_ns(OC_NS, "id") {
        props.push(DavProp::text("oc:id", oc_id(r.storage_id, r.path)));
    }
    if pf.wants_ns(OC_NS, "permissions") {
        props.push(DavProp::text("oc:permissions", r.permissions));
    }
    if pf.wants_ns(OC_NS, "size") {
        props.push(DavProp::text("oc:size", r.stat.size.to_string()));
    }
    if pf.wants_ns(OC_NS, "favorite") {
        props.push(DavProp::text("oc:favorite", "0"));
    }
    if pf.wants_ns(OC_NS, "share-types") {
        props.push(DavProp::raw("oc:share-types", ""));
    }
    if pf.wants_ns(NC_NS, "has-preview") {
        props.push(DavProp::text("nc:has-preview", "false"));
    }
    if pf.wants_ns(NC_NS, "is-encrypted") {
        props.push(DavProp::text("nc:is-encrypted", "0"));
    }
    if r.is_collection {
        if pf.wants_ns(DAV_NS, "quota-used-bytes") {
            props.push(DavProp::text("quota-used-bytes", r.stat.size.to_string()));
        }
        if pf.wants_ns(DAV_NS, "quota-available-bytes") {
            props.push(DavProp::text("quota-available-bytes", QUOTA_UNLIMITED));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    #[test]
    fn file_id_is_stable_numeric_and_path_specific() {
        let s = Uuid::from_u128(1);
        assert_eq!(file_id(s, "a/b.jpg"), file_id(s, "/a/b.jpg/"));
        assert_ne!(file_id(s, "a/b.jpg"), file_id(s, "a/c.jpg"));
        assert_ne!(file_id(s, "a"), file_id(Uuid::from_u128(2), "a"));
        assert!(file_id(s, "a") < 1 << 53);
    }

    #[test]
    fn permissions_follow_writability_and_the_mount_point() {
        assert_eq!(permissions(true, false, false), "G");
        assert_eq!(permissions(true, true, true), "GCK");
        assert_eq!(permissions(true, true, false), "GDNVCK");
        assert_eq!(permissions(false, true, false), "GDNVW");
    }

    #[test]
    fn only_requested_props_are_pushed() {
        let pf = PropFind::parse(
            br#"<d:propfind xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns"
                xmlns:nc="http://nextcloud.org/ns"><d:prop>
                <oc:fileid/><oc:permissions/><nc:has-preview/><d:quota-available-bytes/>
                <oc:unknown-thing/></d:prop></d:propfind>"#,
        );
        let stat = EntryStat {
            entry_type: crate::entity::entry::EntryType::Directory,
            size: 5,
            modified_at: Utc::now(),
            created_at: None,
        };
        let mut props = Vec::new();
        push(
            &mut props,
            &pf,
            &NcResource {
                storage_id: Uuid::from_u128(1),
                path: "d",
                stat: &stat,
                is_collection: true,
                permissions: "GCK",
            },
        );
        let names: Vec<&str> = props.iter().map(|p| p.name).collect();
        assert_eq!(
            names,
            [
                "oc:fileid",
                "oc:permissions",
                "nc:has-preview",
                "quota-available-bytes"
            ]
        );
        assert_eq!(
            pf.missing(&props),
            [(OC_NS.to_string(), "unknown-thing".to_string())]
        );
    }
}
