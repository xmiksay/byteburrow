//! The device description (`MediaServer:1`) and the two service
//! descriptions (SCPD) of ContentDirectory:1 and ConnectionManager:1 —
//! only the actions the server implements, so a control point never sees
//! a write action (ADR 0022).

use quick_xml::escape::escape;
use uuid::Uuid;

pub const DEVICE_TYPE: &str = "urn:schemas-upnp-org:device:MediaServer:1";
pub const CONTENT_DIRECTORY: &str = "urn:schemas-upnp-org:service:ContentDirectory:1";
pub const CONNECTION_MANAGER: &str = "urn:schemas-upnp-org:service:ConnectionManager:1";

/// The MIME types `GetProtocolInfo` lists as sources (what a client may
/// expect; any stored type is served all the same).
pub const SOURCE_TYPES: [&str; 16] = [
    "image/jpeg",
    "image/png",
    "image/gif",
    "image/webp",
    "audio/mpeg",
    "audio/flac",
    "audio/ogg",
    "audio/mp4",
    "audio/wav",
    "audio/aac",
    "video/mp4",
    "video/x-matroska",
    "video/webm",
    "video/quicktime",
    "video/x-msvideo",
    "video/mpeg",
];

/// The device description served at `/description.xml`.
pub fn device(name: &str, uuid: Uuid) -> String {
    let service = |kind: &str| {
        format!(
            "<service><serviceType>urn:schemas-upnp-org:service:{kind}:1</serviceType>\
             <serviceId>urn:upnp-org:serviceId:{kind}</serviceId>\
             <SCPDURL>/scpd/{kind}.xml</SCPDURL><controlURL>/ctl/{kind}</controlURL>\
             <eventSubURL>/evt/{kind}</eventSubURL></service>"
        )
    };
    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
         <root xmlns=\"urn:schemas-upnp-org:device-1-0\" \
         xmlns:dlna=\"urn:schemas-dlna-org:device-1-0\">\
         <specVersion><major>1</major><minor>0</minor></specVersion><device>\
         <deviceType>{DEVICE_TYPE}</deviceType>\
         <dlna:X_DLNADOC>DMS-1.50</dlna:X_DLNADOC>\
         <friendlyName>{}</friendlyName><manufacturer>ByteBurrow</manufacturer>\
         <modelName>ByteBurrow</modelName><modelNumber>{}</modelNumber>\
         <UDN>uuid:{uuid}</UDN><serviceList>{}{}</serviceList></device></root>",
        escape(name),
        env!("CARGO_PKG_VERSION"),
        service("ContentDirectory"),
        service("ConnectionManager"),
    )
}

/// `(argument, direction, related state variable)`.
type Arg = (&'static str, &'static str, &'static str);
/// `(variable, data type, sends events, allowed values)`.
type Var = (&'static str, &'static str, bool, &'static [&'static str]);

fn scpd(actions: &[(&str, &[Arg])], vars: &[Var]) -> String {
    let mut out = String::from(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
         <scpd xmlns=\"urn:schemas-upnp-org:service-1-0\">\
         <specVersion><major>1</major><minor>0</minor></specVersion><actionList>",
    );
    for (name, args) in actions {
        out.push_str(&format!("<action><name>{name}</name><argumentList>"));
        for (arg, dir, var) in *args {
            out.push_str(&format!(
                "<argument><name>{arg}</name><direction>{dir}</direction>\
                 <relatedStateVariable>{var}</relatedStateVariable></argument>"
            ));
        }
        out.push_str("</argumentList></action>");
    }
    out.push_str("</actionList><serviceStateTable>");
    for (name, ty, events, allowed) in vars {
        let events = if *events { "yes" } else { "no" };
        out.push_str(&format!(
            "<stateVariable sendEvents=\"{events}\"><name>{name}</name><dataType>{ty}</dataType>"
        ));
        if !allowed.is_empty() {
            out.push_str("<allowedValueList>");
            for v in *allowed {
                out.push_str(&format!("<allowedValue>{v}</allowedValue>"));
            }
            out.push_str("</allowedValueList>");
        }
        out.push_str("</stateVariable>");
    }
    out.push_str("</serviceStateTable></scpd>");
    out
}

/// ContentDirectory:1 — browse only.
pub fn content_directory() -> String {
    scpd(
        &[
            (
                "GetSearchCapabilities",
                &[("SearchCaps", "out", "SearchCapabilities")],
            ),
            (
                "GetSortCapabilities",
                &[("SortCaps", "out", "SortCapabilities")],
            ),
            ("GetSystemUpdateID", &[("Id", "out", "SystemUpdateID")]),
            (
                "Browse",
                &[
                    ("ObjectID", "in", "A_ARG_TYPE_ObjectID"),
                    ("BrowseFlag", "in", "A_ARG_TYPE_BrowseFlag"),
                    ("Filter", "in", "A_ARG_TYPE_Filter"),
                    ("StartingIndex", "in", "A_ARG_TYPE_Index"),
                    ("RequestedCount", "in", "A_ARG_TYPE_Count"),
                    ("SortCriteria", "in", "A_ARG_TYPE_SortCriteria"),
                    ("Result", "out", "A_ARG_TYPE_Result"),
                    ("NumberReturned", "out", "A_ARG_TYPE_Count"),
                    ("TotalMatches", "out", "A_ARG_TYPE_Count"),
                    ("UpdateID", "out", "A_ARG_TYPE_UpdateID"),
                ],
            ),
        ],
        &[
            ("SearchCapabilities", "string", false, &[]),
            ("SortCapabilities", "string", false, &[]),
            ("SystemUpdateID", "ui4", true, &[]),
            ("A_ARG_TYPE_ObjectID", "string", false, &[]),
            ("A_ARG_TYPE_Result", "string", false, &[]),
            (
                "A_ARG_TYPE_BrowseFlag",
                "string",
                false,
                &["BrowseMetadata", "BrowseDirectChildren"],
            ),
            ("A_ARG_TYPE_Filter", "string", false, &[]),
            ("A_ARG_TYPE_SortCriteria", "string", false, &[]),
            ("A_ARG_TYPE_Index", "ui4", false, &[]),
            ("A_ARG_TYPE_Count", "ui4", false, &[]),
            ("A_ARG_TYPE_UpdateID", "ui4", false, &[]),
        ],
    )
}

/// ConnectionManager:1 — one implicit output connection (id 0).
pub fn connection_manager() -> String {
    scpd(
        &[
            (
                "GetProtocolInfo",
                &[
                    ("Source", "out", "SourceProtocolInfo"),
                    ("Sink", "out", "SinkProtocolInfo"),
                ],
            ),
            (
                "GetCurrentConnectionIDs",
                &[("ConnectionIDs", "out", "CurrentConnectionIDs")],
            ),
            (
                "GetCurrentConnectionInfo",
                &[
                    ("ConnectionID", "in", "A_ARG_TYPE_ConnectionID"),
                    ("RcsID", "out", "A_ARG_TYPE_RcsID"),
                    ("AVTransportID", "out", "A_ARG_TYPE_AVTransportID"),
                    ("ProtocolInfo", "out", "A_ARG_TYPE_ProtocolInfo"),
                    (
                        "PeerConnectionManager",
                        "out",
                        "A_ARG_TYPE_ConnectionManager",
                    ),
                    ("PeerConnectionID", "out", "A_ARG_TYPE_ConnectionID"),
                    ("Direction", "out", "A_ARG_TYPE_Direction"),
                    ("Status", "out", "A_ARG_TYPE_ConnectionStatus"),
                ],
            ),
        ],
        &[
            ("SourceProtocolInfo", "string", true, &[]),
            ("SinkProtocolInfo", "string", true, &[]),
            ("CurrentConnectionIDs", "string", true, &[]),
            (
                "A_ARG_TYPE_ConnectionStatus",
                "string",
                false,
                &[
                    "OK",
                    "ContentFormatMismatch",
                    "InsufficientBandwidth",
                    "UnreliableChannel",
                    "Unknown",
                ],
            ),
            ("A_ARG_TYPE_ConnectionManager", "string", false, &[]),
            (
                "A_ARG_TYPE_Direction",
                "string",
                false,
                &["Input", "Output"],
            ),
            ("A_ARG_TYPE_ProtocolInfo", "string", false, &[]),
            ("A_ARG_TYPE_ConnectionID", "i4", false, &[]),
            ("A_ARG_TYPE_AVTransportID", "i4", false, &[]),
            ("A_ARG_TYPE_RcsID", "i4", false, &[]),
        ],
    )
}

/// The `GetProtocolInfo` source list.
pub fn source_protocols() -> String {
    SOURCE_TYPES
        .iter()
        .map(|t| format!("http-get:*:{t}:*"))
        .collect::<Vec<_>>()
        .join(",")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_device_names_both_services_and_escapes_its_name() {
        let xml = device("Tom & Jerry's", Uuid::from_u128(1));
        assert!(
            xml.contains("<friendlyName>Tom &amp; Jerry&apos;s</friendlyName>"),
            "{xml}"
        );
        assert!(xml.contains("<UDN>uuid:00000000-0000-0000-0000-000000000001</UDN>"));
        assert!(xml.contains("<controlURL>/ctl/ContentDirectory</controlURL>"));
        assert!(xml.contains("<SCPDURL>/scpd/ConnectionManager.xml</SCPDURL>"));
    }

    #[test]
    fn the_scpds_list_no_write_action() {
        let cds = content_directory();
        assert!(cds.contains("<name>Browse</name>"));
        for write in [
            "CreateObject",
            "DestroyObject",
            "UpdateObject",
            "ImportResource",
            "Search",
        ] {
            assert!(!cds.contains(&format!("<name>{write}</name>")), "{write}");
        }
        assert!(connection_manager().contains("<name>GetCurrentConnectionInfo</name>"));
        assert!(source_protocols().starts_with("http-get:*:image/jpeg:*,"));
    }
}
