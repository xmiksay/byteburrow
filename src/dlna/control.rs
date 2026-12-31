//! The control actions (ADR 0022): ContentDirectory — `Browse`,
//! `GetSearchCapabilities`, `GetSortCapabilities`, `GetSystemUpdateID` —
//! and ConnectionManager — `GetProtocolInfo`, `GetCurrentConnectionIDs`,
//! `GetCurrentConnectionInfo`. Every other action (all writes among them)
//! is fault 401.

use axum::response::{IntoResponse, Response};

use super::DlnaServer;
use super::description::source_protocols;
use super::didl;
use super::library::{self, BrowseError, Ctx, Page};
use super::objects::ObjectId;
use super::soap::{Action, Fault, response};

/// Most objects one `Browse` answers with (`RequestedCount` 0 = this many);
/// `TotalMatches` tells the client there is more.
pub const MAX_PAGE: u64 = 500;

const CDS: &str = "ContentDirectory";
const CM: &str = "ConnectionManager";

pub async fn content_directory(server: &DlnaServer, base: &str, action: &Action) -> Response {
    let update_id = server.update_id.to_string();
    match action.name.as_str() {
        "GetSearchCapabilities" => response(CDS, &action.name, &[("SearchCaps", String::new())]),
        "GetSortCapabilities" => response(CDS, &action.name, &[("SortCaps", String::new())]),
        "GetSystemUpdateID" => response(CDS, &action.name, &[("Id", update_id)]),
        "Browse" => match browse(server, base, action).await {
            Ok((result, returned, total)) => response(
                CDS,
                "Browse",
                &[
                    ("Result", result),
                    ("NumberReturned", returned.to_string()),
                    ("TotalMatches", total.to_string()),
                    ("UpdateID", update_id),
                ],
            ),
            Err(fault) => fault.into_response(),
        },
        _ => Fault::InvalidAction.into_response(),
    }
}

fn number(action: &Action, name: &str) -> Result<u64, Fault> {
    match action.arg(name).map(str::trim) {
        None | Some("") => Ok(0),
        Some(n) => n.parse().map_err(|_| Fault::InvalidArgs),
    }
}

/// `(DIDL-Lite, NumberReturned, TotalMatches)` of a `Browse`.
async fn browse(
    server: &DlnaServer,
    base: &str,
    action: &Action,
) -> Result<(String, usize, u64), Fault> {
    let raw_id = action.arg("ObjectID").ok_or(Fault::InvalidArgs)?;
    let flag = action.arg("BrowseFlag").ok_or(Fault::InvalidArgs)?;
    let start = number(action, "StartingIndex")?;
    let requested = number(action, "RequestedCount")?;
    let id = ObjectId::parse(raw_id.trim()).ok_or(Fault::NoSuchObject)?;
    // Never closed, so this only waits for the running `Browse`.
    let _permit = server
        .browse_gate
        .acquire()
        .await
        .map_err(|_| Fault::ActionFailed)?;
    let ctx = Ctx {
        db: &server.db,
        base,
        name: &server.name,
    };
    let fault = |e: BrowseError| match e {
        BrowseError::NoSuchObject => Fault::NoSuchObject,
        BrowseError::Db(e) => {
            tracing::error!(error = %e, object = %id, "DLNA browse failed");
            Fault::ActionFailed
        }
    };
    let (objects, total) = match flag {
        "BrowseMetadata" => (vec![library::metadata(&ctx, &id).await.map_err(fault)?], 1),
        "BrowseDirectChildren" => {
            let limit = if requested == 0 {
                MAX_PAGE
            } else {
                requested.min(MAX_PAGE)
            };
            let page = Page { start, limit };
            let listing = library::children(&ctx, &id, page).await.map_err(fault)?;
            (listing.objects, listing.total)
        }
        _ => return Err(Fault::InvalidArgs),
    };
    Ok((didl::document(&objects), objects.len(), total))
}

pub fn connection_manager(action: &Action) -> Response {
    match action.name.as_str() {
        "GetProtocolInfo" => response(
            CM,
            &action.name,
            &[("Source", source_protocols()), ("Sink", String::new())],
        ),
        "GetCurrentConnectionIDs" => response(CM, &action.name, &[("ConnectionIDs", "0".into())]),
        // The one implicit connection: HTTP streams are not tracked.
        "GetCurrentConnectionInfo" if action.arg("ConnectionID").map(str::trim) == Some("0") => {
            response(
                CM,
                &action.name,
                &[
                    ("RcsID", "-1".into()),
                    ("AVTransportID", "-1".into()),
                    ("ProtocolInfo", String::new()),
                    ("PeerConnectionManager", String::new()),
                    ("PeerConnectionID", "-1".into()),
                    ("Direction", "Output".into()),
                    ("Status", "OK".into()),
                ],
            )
        }
        "GetCurrentConnectionInfo" => Fault::InvalidArgs.into_response(),
        _ => Fault::InvalidAction.into_response(),
    }
}
