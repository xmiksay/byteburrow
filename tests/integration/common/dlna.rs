//! The UPnP/DLNA suites' client side (#99): SOAP requests against the
//! DLNA router and a small DIDL-Lite reader.

use std::path::PathBuf;

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use byteburrow::entity::{storage, task};
use byteburrow::storage::Storage;
use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};
use sea_orm::{ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, Set};

use super::{make_group, make_user, uniq};

/// The host every request names (URLs in answers are built from it).
pub const HOST: &str = "tv.test:8200";

/// A storage rooted next to the test binary, flagged `dlna` or not.
pub async fn storage_of(db: &DatabaseConnection, dlna: bool) -> (Storage, PathBuf) {
    let owner = make_user(db, "dlna", "pw").await;
    let grp = make_group(db).await;
    let root = std::env::current_exe()
        .expect("test binary")
        .with_file_name(format!("integration-dlna-{}", uniq()));
    std::fs::create_dir_all(&root).expect("storage root");
    let row = storage::ActiveModel {
        name: Set(format!("dlna_{dlna}_{}", uniq())),
        path: Set(root.to_string_lossy().into_owned()),
        default_user: Set(owner.id),
        default_group: Set(grp.id),
        ignore_patterns: Set(String::new()),
        dlna: Set(dlna),
        ..Default::default()
    }
    .insert(db)
    .await
    .expect("insert storage");
    (Storage::new(row), root)
}

/// Run every queued `metadata` and `audio_meta` task (core's fallback: no
/// worker in the scratch database).
pub async fn settle(db: &DatabaseConnection) {
    let ids: Vec<uuid::Uuid> = task::Entity::find()
        .filter(task::Column::Kind.is_in(["metadata", "audio_meta"]))
        .all(db)
        .await
        .expect("tasks")
        .into_iter()
        .map(|t| t.id)
        .collect();
    byteburrow::job::run_tasks_until_settled(db, &ids)
        .await
        .expect("run tasks");
}

/// The DLNA router over `db`.
pub fn server(db: &DatabaseConnection) -> Router {
    let server = byteburrow::dlna::DlnaServer::new(
        db.clone(),
        "Test Server",
        PathBuf::from(super::thumbnail_dir()),
        "127.0.0.1:8200".parse().expect("addr"),
    );
    byteburrow::dlna::router(std::sync::Arc::new(server))
}

/// One DIDL-Lite object as the tests look at it.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Obj {
    pub container: bool,
    pub id: String,
    pub parent: String,
    pub title: String,
    pub class: String,
    pub child_count: Option<u64>,
    pub url: Option<String>,
    pub protocol: Option<String>,
    pub size: Option<String>,
    pub duration: Option<String>,
    pub resolution: Option<String>,
    pub art: Option<String>,
    pub artist: Option<String>,
    pub track: Option<String>,
}

/// What a `Browse` answered: the objects, `NumberReturned`, `TotalMatches`.
#[derive(Debug)]
pub struct Browsed {
    pub objects: Vec<Obj>,
    pub returned: u64,
    pub total: u64,
}

impl Browsed {
    pub fn titles(&self) -> Vec<&str> {
        self.objects.iter().map(|o| o.title.as_str()).collect()
    }

    pub fn ids(&self) -> Vec<&str> {
        self.objects.iter().map(|o| o.id.as_str()).collect()
    }

    pub fn by_title(&self, title: &str) -> &Obj {
        self.objects
            .iter()
            .find(|o| o.title == title)
            .unwrap_or_else(|| panic!("no {title:?} in {:?}", self.titles()))
    }
}

/// An element: its name, its attributes and its text.
type Element = (String, Vec<(String, String)>, String);

/// An element's name and attributes, with no text yet.
fn element(e: &BytesStart<'_>) -> Element {
    let attrs = e
        .attributes()
        .flatten()
        .map(|a| {
            let key = a.key.as_ref().to_string();
            let value = a
                .normalized_value(quick_xml::XmlVersion::default())
                .map(|v| v.into_owned())
                .unwrap_or_default();
            (key, value)
        })
        .collect();
    let name = e.name().as_ref().to_string();
    (name, attrs, String::new())
}

/// The elements of a (flat) XML document by local name, with their text
/// and the start tag's attributes, in order.
fn elements(xml: &str) -> Vec<Element> {
    let mut reader = Reader::from_str(xml);
    let mut out: Vec<Element> = Vec::new();
    let mut open: Vec<usize> = Vec::new();
    loop {
        match reader.read_event().expect("valid xml") {
            Event::Start(e) => {
                out.push(element(&e));
                open.push(out.len() - 1);
            }
            Event::Empty(e) => out.push(element(&e)),
            Event::Text(t) => {
                if let Some(&i) = open.last() {
                    out[i].2.push_str(&t.xml10_content());
                }
            }
            Event::GeneralRef(r) => {
                if let Some(&i) = open.last() {
                    byteburrow::xml::push_general_ref(&mut out[i].2, &r);
                }
            }
            Event::End(_) => {
                open.pop();
            }
            Event::Eof => return out,
            _ => {}
        }
    }
}

fn get<'a>(attrs: &'a [(String, String)], key: &str) -> Option<&'a String> {
    attrs.iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

/// The objects of a DIDL-Lite document.
pub fn didl(xml: &str) -> Vec<Obj> {
    let mut objects: Vec<Obj> = Vec::new();
    for (name, attrs, text) in elements(xml) {
        match name.as_str() {
            "container" | "item" => objects.push(Obj {
                container: name == "container",
                id: get(&attrs, "id").cloned().unwrap_or_default(),
                parent: get(&attrs, "parentID").cloned().unwrap_or_default(),
                child_count: get(&attrs, "childCount").and_then(|n| n.parse().ok()),
                ..Default::default()
            }),
            other => {
                let Some(o) = objects.last_mut() else {
                    continue;
                };
                match other {
                    "dc:title" => o.title = text,
                    "upnp:class" => o.class = text,
                    "upnp:albumArtURI" => o.art = Some(text),
                    "upnp:artist" => o.artist = Some(text),
                    "upnp:originalTrackNumber" => o.track = Some(text),
                    "res" => {
                        o.url = Some(text);
                        o.protocol = get(&attrs, "protocolInfo").cloned();
                        o.size = get(&attrs, "size").cloned();
                        o.duration = get(&attrs, "duration").cloned();
                        o.resolution = get(&attrs, "resolution").cloned();
                    }
                    _ => {}
                }
            }
        }
    }
    objects
}

/// A SOAP request of `action` with `args` to the control URL of `service`.
pub fn soap(service: &str, action: &str, args: &[(&str, &str)]) -> Request<Body> {
    let args: String = args
        .iter()
        .map(|(k, v)| format!("<{k}>{}</{k}>", quick_xml::escape::escape(*v)))
        .collect();
    let body = format!(
        "<?xml version=\"1.0\"?><s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" \
         s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\"><s:Body>\
         <u:{action} xmlns:u=\"urn:schemas-upnp-org:service:{service}:1\">{args}</u:{action}>\
         </s:Body></s:Envelope>"
    );
    Request::builder()
        .method(Method::POST)
        .uri(format!("/ctl/{service}"))
        .header(header::HOST, HOST)
        .header(header::CONTENT_TYPE, "text/xml; charset=\"utf-8\"")
        .header(
            "SOAPACTION",
            format!("\"urn:schemas-upnp-org:service:{service}:1#{action}\""),
        )
        .body(Body::from(body))
        .expect("request")
}

/// The text of every output argument of a SOAP answer, by name.
pub fn outputs(body: &str) -> Vec<(String, String)> {
    elements(body)
        .into_iter()
        .filter(|(name, _, _)| !name.contains(':'))
        .map(|(name, _, text)| (name, text))
        .collect()
}

fn output<'a>(outs: &'a [(String, String)], name: &str) -> &'a str {
    outs.iter()
        .find(|(n, _)| n == name)
        .map(|(_, v)| v.as_str())
        .unwrap_or_else(|| panic!("no {name} in {outs:?}"))
}

/// `Browse` `id`; panics unless it succeeds.
pub async fn browse(app: &Router, id: &str, flag: &str, start: u64, count: u64) -> Browsed {
    let (status, body) = try_browse(app, id, flag, start, count).await;
    assert_eq!(status, StatusCode::OK, "browse {id}: {body}");
    let outs = outputs(&body);
    Browsed {
        objects: didl(output(&outs, "Result")),
        returned: output(&outs, "NumberReturned").parse().expect("count"),
        total: output(&outs, "TotalMatches").parse().expect("count"),
    }
}

/// `BrowseDirectChildren` of `id`, all of them.
pub async fn children(app: &Router, id: &str) -> Browsed {
    browse(app, id, "BrowseDirectChildren", 0, 0).await
}

/// `BrowseMetadata` of `id`.
pub async fn metadata(app: &Router, id: &str) -> Obj {
    let b = browse(app, id, "BrowseMetadata", 0, 0).await;
    assert_eq!((b.returned, b.total), (1, 1));
    b.objects.into_iter().next().expect("one object")
}

pub async fn try_browse(
    app: &Router,
    id: &str,
    flag: &str,
    start: u64,
    count: u64,
) -> (StatusCode, String) {
    let (start, count) = (start.to_string(), count.to_string());
    let req = soap(
        "ContentDirectory",
        "Browse",
        &[
            ("ObjectID", id),
            ("BrowseFlag", flag),
            ("Filter", "*"),
            ("StartingIndex", &start),
            ("RequestedCount", &count),
            ("SortCriteria", ""),
        ],
    );
    let (status, _, body) = super::send(app.clone(), req).await;
    (status, body)
}

/// The UPnP error code of a fault answer.
pub fn fault_code(body: &str) -> u16 {
    output(&outputs(body), "errorCode")
        .parse()
        .expect("error code")
}
