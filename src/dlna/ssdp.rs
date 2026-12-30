//! SSDP messages (UPnP Device Architecture 1.0, ADR 0022): the `NOTIFY`
//! announcements and the `M-SEARCH` answers are built here, the requests
//! parsed here; [`super::ssdp_loop`] moves them over the network.

use std::time::Duration;

use uuid::Uuid;

use super::description::{CONNECTION_MANAGER, CONTENT_DIRECTORY, DEVICE_TYPE};

/// The SSDP multicast group and port.
pub const GROUP: std::net::Ipv4Addr = std::net::Ipv4Addr::new(239, 255, 255, 250);
pub const PORT: u16 = 1900;
/// How long an announcement stays valid (`CACHE-CONTROL: max-age`).
pub const MAX_AGE_SECS: u64 = 1800;
/// The `SERVER`/`USER-AGENT` product tokens.
pub fn server_token() -> String {
    format!(
        "Linux/1.0 UPnP/1.0 ByteBurrow/{}",
        env!("CARGO_PKG_VERSION")
    )
}

/// Who the server is: its UUID and its description's URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    pub uuid: Uuid,
    pub location: String,
}

impl Device {
    /// The five notification types: root device, the device itself, its
    /// type and its two services.
    pub fn targets(&self) -> [String; 5] {
        [
            "upnp:rootdevice".to_string(),
            format!("uuid:{}", self.uuid),
            DEVICE_TYPE.to_string(),
            CONTENT_DIRECTORY.to_string(),
            CONNECTION_MANAGER.to_string(),
        ]
    }

    /// The unique service name of `target`.
    fn usn(&self, target: &str) -> String {
        let udn = format!("uuid:{}", self.uuid);
        if target == udn {
            udn
        } else {
            format!("{udn}::{target}")
        }
    }

    /// `NOTIFY ssdp:alive` (or `ssdp:byebye`) for every target.
    pub fn notify(&self, alive: bool) -> Vec<String> {
        self.targets()
            .iter()
            .map(|nt| {
                let mut msg = format!(
                    "NOTIFY * HTTP/1.1\r\nHOST: {GROUP}:{PORT}\r\nNT: {nt}\r\nNTS: ssdp:{}\r\nUSN: {}\r\n",
                    if alive { "alive" } else { "byebye" },
                    self.usn(nt)
                );
                if alive {
                    msg.push_str(&format!(
                        "CACHE-CONTROL: max-age={MAX_AGE_SECS}\r\nLOCATION: {}\r\nSERVER: {}\r\n",
                        self.location,
                        server_token()
                    ));
                }
                msg.push_str("\r\n");
                msg
            })
            .collect()
    }

    /// The answers to an `M-SEARCH` for `st`: one per matching target
    /// (`ssdp:all` matches all five); none when `st` is not ours.
    pub fn answers(&self, st: &str, date: &str) -> Vec<String> {
        self.targets()
            .iter()
            .filter(|t| st == "ssdp:all" || st == t.as_str())
            .map(|t| {
                format!(
                    "HTTP/1.1 200 OK\r\nCACHE-CONTROL: max-age={MAX_AGE_SECS}\r\nDATE: {date}\r\n\
                     EXT:\r\nLOCATION: {}\r\nSERVER: {}\r\nST: {t}\r\nUSN: {}\r\n\r\n",
                    self.location,
                    server_token(),
                    self.usn(t)
                )
            })
            .collect()
    }
}

/// A parsed `M-SEARCH` request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Search {
    /// The search target.
    pub st: String,
    /// How long the answer may be delayed (`MX`, capped by the caller).
    pub mx: Duration,
}

/// The `M-SEARCH` in `datagram`; `None` for anything else (`NOTIFY`s of
/// other devices, answers, garbage) or a search without `ssdp:discover`.
pub fn parse_search(datagram: &[u8]) -> Option<Search> {
    let text = std::str::from_utf8(datagram).ok()?;
    let mut lines = text.split("\r\n");
    let request = lines.next()?;
    if !request.eq_ignore_ascii_case("M-SEARCH * HTTP/1.1") {
        return None;
    }
    let (mut st, mut man, mut mx) = (None, None, 1u64);
    for line in lines.take_while(|l| !l.is_empty()) {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        match name.trim().to_ascii_uppercase().as_str() {
            "ST" => st = Some(value.to_string()),
            "MAN" => man = Some(value.trim_matches('"').to_string()),
            "MX" => mx = value.parse().unwrap_or(1),
            _ => {}
        }
    }
    if man.as_deref() != Some("ssdp:discover") {
        return None;
    }
    Some(Search {
        st: st.filter(|s| !s.is_empty())?,
        mx: Duration::from_secs(mx),
    })
}

/// IMF-fixdate for the `DATE` header.
pub fn http_date(now: chrono::DateTime<chrono::Utc>) -> String {
    now.format("%a, %d %b %Y %H:%M:%S GMT").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device() -> Device {
        Device {
            uuid: Uuid::from_u128(0xab),
            location: "http://192.168.1.2:8200/description.xml".into(),
        }
    }

    fn header<'a>(msg: &'a str, name: &str) -> Option<&'a str> {
        msg.split("\r\n")
            .find_map(|l| l.strip_prefix(&format!("{name}: ")))
    }

    #[test]
    fn alive_announces_every_target_with_location_and_max_age() {
        let msgs = device().notify(true);
        assert_eq!(msgs.len(), 5);
        let udn = "uuid:00000000-0000-0000-0000-0000000000ab";
        for msg in &msgs {
            assert!(msg.starts_with("NOTIFY * HTTP/1.1\r\nHOST: 239.255.255.250:1900\r\n"));
            assert!(msg.ends_with("\r\n\r\n"));
            assert_eq!(header(msg, "NTS"), Some("ssdp:alive"));
            assert_eq!(header(msg, "CACHE-CONTROL"), Some("max-age=1800"));
            assert_eq!(
                header(msg, "LOCATION"),
                Some("http://192.168.1.2:8200/description.xml")
            );
            assert!(header(msg, "SERVER").unwrap().contains("UPnP/1.0"));
        }
        assert_eq!(header(&msgs[0], "NT"), Some("upnp:rootdevice"));
        assert_eq!(
            header(&msgs[0], "USN"),
            Some(format!("{udn}::upnp:rootdevice").as_str())
        );
        assert_eq!(
            header(&msgs[1], "USN"),
            Some(udn),
            "the device's own USN is bare"
        );
        assert_eq!(header(&msgs[2], "NT"), Some(DEVICE_TYPE));
        assert_eq!(header(&msgs[3], "NT"), Some(CONTENT_DIRECTORY));
        assert_eq!(header(&msgs[4], "NT"), Some(CONNECTION_MANAGER));
    }

    #[test]
    fn byebye_carries_no_location() {
        for msg in device().notify(false) {
            assert_eq!(header(&msg, "NTS"), Some("ssdp:byebye"));
            assert_eq!(header(&msg, "LOCATION"), None);
        }
    }

    #[test]
    fn searches_are_answered_per_matching_target() {
        let date = http_date(chrono::DateTime::from_timestamp(0, 0).unwrap());
        assert_eq!(date, "Thu, 01 Jan 1970 00:00:00 GMT");
        let d = device();
        assert_eq!(d.answers("ssdp:all", &date).len(), 5);
        let one = d.answers(CONTENT_DIRECTORY, &date);
        assert_eq!(one.len(), 1);
        assert!(one[0].starts_with("HTTP/1.1 200 OK\r\n"));
        assert_eq!(header(&one[0], "ST"), Some(CONTENT_DIRECTORY));
        assert_eq!(header(&one[0], "DATE"), Some(date.as_str()));
        assert!(one[0].contains("\r\nEXT:\r\n"));
        assert_eq!(
            d.answers("uuid:00000000-0000-0000-0000-0000000000ab", &date)
                .len(),
            1
        );
        assert!(
            d.answers("urn:schemas-upnp-org:device:MediaRenderer:1", &date)
                .is_empty()
        );
    }

    #[test]
    fn m_search_requests_parse() {
        let req = b"M-SEARCH * HTTP/1.1\r\nHOST: 239.255.255.250:1900\r\n\
                    MAN: \"ssdp:discover\"\r\nmx: 3\r\nST: upnp:rootdevice\r\n\r\n";
        assert_eq!(
            parse_search(req),
            Some(Search {
                st: "upnp:rootdevice".into(),
                mx: Duration::from_secs(3)
            })
        );
        let no_mx = b"M-SEARCH * HTTP/1.1\r\nMAN: \"ssdp:discover\"\r\nST: ssdp:all\r\n\r\n";
        assert_eq!(parse_search(no_mx).unwrap().mx, Duration::from_secs(1));
        for other in [
            &b"NOTIFY * HTTP/1.1\r\nNT: upnp:rootdevice\r\n\r\n"[..],
            b"HTTP/1.1 200 OK\r\nST: ssdp:all\r\n\r\n",
            b"M-SEARCH * HTTP/1.1\r\nST: ssdp:all\r\n\r\n",
            b"M-SEARCH * HTTP/1.1\r\nMAN: \"ssdp:discover\"\r\n\r\n",
            b"\xff\xfe",
        ] {
            assert_eq!(parse_search(other), None, "{other:?}");
        }
    }
}
