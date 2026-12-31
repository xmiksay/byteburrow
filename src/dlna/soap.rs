//! SOAP for the UPnP control URLs (ADR 0022): the action is the first
//! element inside the envelope's `Body`, its arguments are that element's
//! children (text only). Answers are `<u:{Action}Response>` envelopes, and
//! errors are UPnP faults (HTTP 500 with a `UPnPError` detail).

use std::collections::HashMap;

use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use quick_xml::Reader;
use quick_xml::escape::escape;
use quick_xml::events::Event;

use crate::xml::push_general_ref;

/// Largest control request body read.
pub const MAX_BODY: usize = 64 * 1024;

/// A parsed control request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Action {
    pub name: String,
    pub args: HashMap<String, String>,
}

impl Action {
    pub fn arg(&self, name: &str) -> Option<&str> {
        self.args.get(name).map(String::as_str)
    }
}

/// The action of a SOAP envelope; `None` when it is not one.
pub fn parse(body: &str) -> Option<Action> {
    let mut reader = Reader::from_str(body);
    let mut depth = 0usize;
    // Depth of `Body`, of the action, and the argument being read.
    let mut body_at = None;
    let mut action: Option<Action> = None;
    let mut arg: Option<(String, String)> = None;
    loop {
        match reader.read_event().ok()? {
            Event::Start(e) => {
                depth += 1;
                let name = e.local_name().as_ref().to_string();
                match (body_at, &action) {
                    (None, _) if name == "Body" => body_at = Some(depth),
                    (Some(b), None) if depth == b + 1 => {
                        action = Some(Action {
                            name,
                            args: HashMap::new(),
                        })
                    }
                    (Some(b), Some(_)) if depth == b + 2 => arg = Some((name, String::new())),
                    _ => {}
                }
            }
            Event::Empty(e) => {
                let name = e.local_name().as_ref().to_string();
                match (body_at, action.as_mut()) {
                    (Some(b), None) if depth == b => {
                        return Some(Action {
                            name,
                            args: HashMap::new(),
                        });
                    }
                    (Some(b), Some(a)) if depth == b + 1 => {
                        a.args.insert(name, String::new());
                    }
                    _ => {}
                }
            }
            Event::Text(t) => {
                if let Some((_, value)) = arg.as_mut() {
                    value.push_str(&t.xml10_content());
                }
            }
            Event::GeneralRef(r) => {
                if let Some((_, value)) = arg.as_mut() {
                    push_general_ref(value, &r);
                }
            }
            Event::End(_) => {
                if let (Some(b), Some(a)) = (body_at, action.as_mut()) {
                    if depth == b + 2
                        && let Some((name, value)) = arg.take()
                    {
                        a.args.insert(name, value.trim().to_string());
                    }
                    if depth == b + 1 {
                        return action;
                    }
                }
                depth = depth.checked_sub(1)?;
            }
            Event::Eof => return None,
            _ => {}
        }
    }
}

/// An `{action}Response` of `service` with the output arguments `out`
/// (values escaped here).
pub fn response(service: &str, action: &str, out: &[(&str, String)]) -> Response {
    let mut args = String::new();
    for (name, value) in out {
        args.push_str(&format!("<{name}>{}</{name}>", escape(value.as_str())));
    }
    envelope(
        StatusCode::OK,
        format!(
            "<u:{action}Response xmlns:u=\"urn:schemas-upnp-org:service:{service}:1\">\
             {args}</u:{action}Response>"
        ),
    )
}

/// UPnP error codes the server answers with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    InvalidAction = 401,
    InvalidArgs = 402,
    ActionFailed = 501,
    NoSuchObject = 701,
}

impl Fault {
    fn description(self) -> &'static str {
        match self {
            Fault::InvalidAction => "Invalid Action",
            Fault::InvalidArgs => "Invalid Args",
            Fault::ActionFailed => "Action Failed",
            Fault::NoSuchObject => "No such object",
        }
    }
}

impl IntoResponse for Fault {
    fn into_response(self) -> Response {
        envelope(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!(
                "<s:Fault><faultcode>s:Client</faultcode><faultstring>UPnPError</faultstring>\
                 <detail><UPnPError xmlns=\"urn:schemas-upnp-org:control-1-0\">\
                 <errorCode>{}</errorCode><errorDescription>{}</errorDescription>\
                 </UPnPError></detail></s:Fault>",
                self as u16,
                self.description()
            ),
        )
    }
}

fn envelope(status: StatusCode, body: String) -> Response {
    let xml = format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
         <s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" \
         s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\">\
         <s:Body>{body}</s:Body></s:Envelope>"
    );
    (status, [(header::CONTENT_TYPE, xml_type())], xml).into_response()
}

/// `text/xml; charset="utf-8"`, the type of every XML answer.
pub fn xml_type() -> HeaderValue {
    HeaderValue::from_static("text/xml; charset=\"utf-8\"")
}

#[cfg(test)]
mod tests {
    use super::*;

    const BROWSE: &str = r#"<?xml version="1.0"?>
<s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/" s:encodingStyle="http://schemas.xmlsoap.org/soap/encoding/">
  <s:Body>
    <u:Browse xmlns:u="urn:schemas-upnp-org:service:ContentDirectory:1">
      <ObjectID>music/artists/AC%2FDC</ObjectID>
      <BrowseFlag>BrowseDirectChildren</BrowseFlag>
      <Filter>*</Filter>
      <StartingIndex>0</StartingIndex>
      <RequestedCount>10</RequestedCount>
      <SortCriteria></SortCriteria>
      <Extra/>
    </u:Browse>
  </s:Body>
</s:Envelope>"#;

    #[test]
    fn parses_the_action_and_its_arguments() {
        let action = parse(BROWSE).expect("action");
        assert_eq!(action.name, "Browse");
        assert_eq!(action.arg("ObjectID"), Some("music/artists/AC%2FDC"));
        assert_eq!(action.arg("BrowseFlag"), Some("BrowseDirectChildren"));
        assert_eq!(action.arg("RequestedCount"), Some("10"));
        assert_eq!(action.arg("SortCriteria"), Some(""));
        assert_eq!(action.arg("Extra"), Some(""));
        assert_eq!(action.arg("Missing"), None);
    }

    #[test]
    fn entities_are_resolved_and_empty_actions_parse() {
        let body = "<s:Envelope xmlns:s=\"x\"><s:Body><u:X xmlns:u=\"y\">\
                    <A>a &amp; b</A></u:X></s:Body></s:Envelope>";
        assert_eq!(parse(body).unwrap().arg("A"), Some("a & b"));
        let empty = "<s:Envelope xmlns:s=\"x\"><s:Body><u:GetSystemUpdateID xmlns:u=\"y\"/>\
                     </s:Body></s:Envelope>";
        assert_eq!(parse(empty).unwrap().name, "GetSystemUpdateID");
    }

    #[test]
    fn non_envelopes_are_refused() {
        for bad in [
            "",
            "not xml",
            "<a><b/></a>",
            "<s:Envelope><s:Body></s:Body></s:Envelope>",
        ] {
            assert_eq!(parse(bad), None, "{bad:?}");
        }
    }

    #[tokio::test]
    async fn faults_and_responses_are_soap_envelopes() {
        let res = Fault::NoSuchObject.into_response();
        assert_eq!(res.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let body = axum::body::to_bytes(res.into_body(), 4096).await.unwrap();
        let text = String::from_utf8(body.to_vec()).unwrap();
        assert!(text.contains("<errorCode>701</errorCode>"), "{text}");
        let res = response(
            "ContentDirectory",
            "GetSystemUpdateID",
            &[("Id", "<1>".into())],
        );
        let body = axum::body::to_bytes(res.into_body(), 4096).await.unwrap();
        let text = String::from_utf8(body.to_vec()).unwrap();
        assert!(
            text.contains("<u:GetSystemUpdateIDResponse xmlns:u=\"urn:schemas-upnp-org:service:ContentDirectory:1\"><Id>&lt;1&gt;</Id>"),
            "{text}"
        );
    }
}
