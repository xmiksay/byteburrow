//! The FTP wire format of the drop server (RFC 959, RFC 2428 for `EPSV`):
//! command lines in, replies out, `LIST` lines and the passive-mode
//! replies. Pure functions, no I/O.

use std::fmt::Write;
use std::net::{IpAddr, Ipv4Addr};

use chrono::{DateTime, Datelike, Utc};
use secrecy::SecretString;

/// Longest command line the control channel takes, `CRLF` included; a
/// longer one closes the connection (no unbounded buffering). Ample for a
/// verb and a path.
pub const MAX_LINE: usize = 2048;

/// The FTP verbs a log may name: the drop's own and the common ones it
/// refuses. Any other verb-shaped line is logged as `?` — a short
/// all-letter password sent on its own line must never reach a log.
const KNOWN_VERBS: &[&str] = &[
    "USER", "PASS", "SYST", "FEAT", "OPTS", "TYPE", "MODE", "STRU", "ALLO", "PWD", "XPWD", "CWD",
    "XCWD", "CDUP", "XCUP", "MKD", "XMKD", "STOR", "DELE", "RNFR", "RNTO", "LIST", "NLST", "PASV",
    "EPSV", "NOOP", "QUIT", "RETR", "PORT", "EPRT", "SIZE", "MDTM", "MLSD", "MLST", "APPE", "REST",
    "RMD", "XRMD", "STOU", "SITE", "ABOR", "ACCT", "REIN", "SMNT", "HELP", "STAT", "AUTH", "PBSZ",
    "PROT", "CCC", "LANG", "HOST", "CLNT",
];

/// One parsed command line. The `USER` and `PASS` arguments are
/// [`SecretString`]s: a password typed into the username field must never
/// reach a log, so no `Debug` of a command shows them.
#[derive(Debug)]
pub enum Command {
    User(SecretString),
    Pass(SecretString),
    Syst,
    Feat,
    Opts(String),
    Type(String),
    Mode(String),
    Stru(String),
    /// `ALLO`, whatever its arguments: nothing to reserve.
    Allo,
    Pwd,
    Cwd(String),
    Cdup,
    Mkd(String),
    Stor(String),
    Dele(String),
    Rnfr(String),
    Rnto(String),
    List(Option<String>),
    Nlst(Option<String>),
    Pasv,
    Epsv(Option<String>),
    Noop,
    Quit,
    /// A command the drop server does not implement (`RETR`, `PORT`,
    /// `SIZE`, …): `502`, nothing read or touched. Holds the verb when it
    /// is a known one ([`KNOWN_VERBS`]), else `?`.
    Unsupported(&'static str),
    /// A command that needs an argument and came without one: `501`.
    MissingArgument(&'static str),
}

impl Command {
    /// The verb, for logs (never the argument).
    pub fn verb(&self) -> &str {
        match self {
            Self::User(_) => "USER",
            Self::Pass(_) => "PASS",
            Self::Syst => "SYST",
            Self::Feat => "FEAT",
            Self::Opts(_) => "OPTS",
            Self::Type(_) => "TYPE",
            Self::Mode(_) => "MODE",
            Self::Stru(_) => "STRU",
            Self::Allo => "ALLO",
            Self::Pwd => "PWD",
            Self::Cwd(_) => "CWD",
            Self::Cdup => "CDUP",
            Self::Mkd(_) => "MKD",
            Self::Stor(_) => "STOR",
            Self::Dele(_) => "DELE",
            Self::Rnfr(_) => "RNFR",
            Self::Rnto(_) => "RNTO",
            Self::List(_) => "LIST",
            Self::Nlst(_) => "NLST",
            Self::Pasv => "PASV",
            Self::Epsv(_) => "EPSV",
            Self::Noop => "NOOP",
            Self::Quit => "QUIT",
            Self::Unsupported(verb) => verb,
            Self::MissingArgument(verb) => verb,
        }
    }

    /// Allowed before login.
    pub fn before_login(&self) -> bool {
        matches!(
            self,
            Self::User(_)
                | Self::Pass(_)
                | Self::Syst
                | Self::Feat
                | Self::Opts(_)
                | Self::Noop
                | Self::Quit
                | Self::Unsupported(_)
                | Self::MissingArgument(_)
        )
    }
}

/// Parse one command line (with or without its `CRLF`). `None` for a line
/// that is not UTF-8 or has no verb (`500`). The verb is case-insensitive;
/// the argument is everything after the first space, kept as sent (a file
/// name may start or end with a space).
pub fn parse(line: &[u8]) -> Option<Command> {
    let line = std::str::from_utf8(line).ok()?;
    let line = line.strip_suffix('\n').unwrap_or(line);
    let line = line.strip_suffix('\r').unwrap_or(line);
    let (verb, arg) = match line.split_once(' ') {
        Some((verb, arg)) => (verb, Some(arg)),
        None => (line, None),
    };
    if verb.is_empty() {
        return None;
    }
    if verb.len() > 4 || !verb.chars().all(|c| c.is_ascii_alphabetic()) {
        // Not shaped like a verb — maybe a password sent on its own line:
        // never kept, so never logged.
        return Some(Command::Unsupported("?"));
    }
    let verb = verb.to_ascii_uppercase();
    let arg = arg.filter(|a| !a.is_empty());
    macro_rules! needs {
        ($name:literal, $variant:expr) => {
            match arg {
                Some(a) => $variant(a.to_owned()),
                None => Command::MissingArgument($name),
            }
        };
    }
    Some(match verb.as_str() {
        "USER" => needs!("USER", |a: String| Command::User(a.into())),
        // An empty password is still a login attempt (and a failed one).
        "PASS" => Command::Pass(arg.unwrap_or_default().to_owned().into()),
        "SYST" => Command::Syst,
        "FEAT" => Command::Feat,
        "OPTS" => needs!("OPTS", Command::Opts),
        "TYPE" => needs!("TYPE", Command::Type),
        "MODE" => needs!("MODE", Command::Mode),
        "STRU" => needs!("STRU", Command::Stru),
        "ALLO" => Command::Allo,
        "PWD" | "XPWD" => Command::Pwd,
        "CWD" | "XCWD" => needs!("CWD", Command::Cwd),
        "CDUP" | "XCUP" => Command::Cdup,
        "MKD" | "XMKD" => needs!("MKD", Command::Mkd),
        "STOR" => needs!("STOR", Command::Stor),
        "DELE" => needs!("DELE", Command::Dele),
        "RNFR" => needs!("RNFR", Command::Rnfr),
        "RNTO" => needs!("RNTO", Command::Rnto),
        "LIST" => Command::List(arg.map(str::to_owned)),
        "NLST" => Command::Nlst(arg.map(str::to_owned)),
        "PASV" => Command::Pasv,
        "EPSV" => Command::Epsv(arg.map(str::to_owned)),
        "NOOP" => Command::Noop,
        "QUIT" => Command::Quit,
        _ => Command::Unsupported(KNOWN_VERBS.iter().find(|v| **v == verb).map_or("?", |v| v)),
    })
}

/// The path argument of `LIST`/`NLST` without the `ls` options many
/// clients send (`LIST -la`, `LIST -a dir`); `None` = the current folder.
pub fn listing_path(arg: Option<&str>) -> Option<&str> {
    let mut rest = arg?.trim_start();
    while rest.starts_with('-') {
        rest = rest.split_once(' ').map_or("", |(_, r)| r).trim_start();
    }
    (!rest.is_empty()).then_some(rest)
}

/// A reply: a code and one or more lines of text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
    pub code: u16,
    lines: Vec<String>,
}

impl Reply {
    pub fn new(code: u16, text: impl Into<String>) -> Self {
        Self {
            code,
            lines: vec![text.into()],
        }
    }

    /// A multi-line reply (`FEAT`): `code-first`, the middle lines indented
    /// by a space, `code last`.
    pub fn multi(code: u16, lines: &[&str]) -> Self {
        Self {
            code,
            lines: lines.iter().map(|l| (*l).to_owned()).collect(),
        }
    }

    /// The reply as sent: `CRLF`-terminated lines, any `CR`/`LF` inside a
    /// text replaced by a space so a text can never forge a reply line.
    pub fn to_wire(&self) -> String {
        let clean = |s: &str| s.replace(['\r', '\n'], " ");
        let mut out = String::new();
        let last = self.lines.len().saturating_sub(1);
        for (i, line) in self.lines.iter().enumerate() {
            let line = clean(line);
            // `write!` into a `String` cannot fail.
            let _ = match (i, i == last) {
                (0, true) => write!(out, "{} {line}\r\n", self.code),
                (0, false) => write!(out, "{}-{line}\r\n", self.code),
                (_, true) => write!(out, "{} {line}\r\n", self.code),
                (_, false) => write!(out, " {line}\r\n"),
            };
        }
        if self.lines.is_empty() {
            let _ = write!(out, "{} \r\n", self.code);
        }
        out
    }
}

/// A path as a `257` reply quotes it: `"` doubled (RFC 959 appendix II).
pub fn quote_path(path: &str) -> String {
    format!("\"{}\"", path.replace('"', "\"\""))
}

/// The `227` reply announcing `ip:port`.
pub fn pasv_reply(ip: Ipv4Addr, port: u16) -> Reply {
    let [a, b, c, d] = ip.octets();
    let (p1, p2) = (port >> 8, port & 0xff);
    Reply::new(
        227,
        format!("Entering Passive Mode ({a},{b},{c},{d},{p1},{p2})"),
    )
}

/// The `229` reply announcing `port` on the control connection's address.
pub fn epsv_reply(port: u16) -> Reply {
    Reply::new(229, format!("Entering Extended Passive Mode (|||{port}|)"))
}

/// What an `EPSV` asks for (RFC 2428).
#[derive(Debug, PartialEq, Eq)]
pub enum EpsvRequest {
    /// Open a passive port: bare `EPSV` or the control connection's
    /// network protocol (`1` IPv4, `2` IPv6).
    Open,
    /// `EPSV ALL`: from now on only `EPSV` opens a data port.
    All,
}

/// The `EPSV` argument checked against the control connection's local
/// address: `522` for the other network protocol, `501` for no number.
pub fn epsv_request(arg: Option<&str>, local: IpAddr) -> Result<EpsvRequest, Reply> {
    let Some(arg) = arg.map(str::trim).filter(|a| !a.is_empty()) else {
        return Ok(EpsvRequest::Open);
    };
    if arg.eq_ignore_ascii_case("ALL") {
        return Ok(EpsvRequest::All);
    }
    if !arg.bytes().all(|b| b.is_ascii_digit()) {
        return Err(Reply::new(501, "Syntax error in arguments"));
    }
    let ours = if local.to_canonical().is_ipv4() { 1 } else { 2 };
    if arg.parse::<u64>().ok() == Some(ours) {
        Ok(EpsvRequest::Open)
    } else {
        Err(Reply::new(
            522,
            format!("Network protocol not supported, use ({ours})"),
        ))
    }
}

/// One `LIST` line in the Unix `ls -l` format most clients parse: mode,
/// links, owner, group, size, date (time within the last six months, else
/// the year) and name.
pub fn list_line(
    name: &str,
    dir: bool,
    size: u64,
    modified: DateTime<Utc>,
    now: DateTime<Utc>,
) -> String {
    let mode = if dir { "drwxr-xr-x" } else { "-rw-r--r--" };
    let age = now.signed_duration_since(modified);
    let recent = age.num_days() < 180 && age.num_seconds() > -3600;
    let date = if recent {
        modified.format("%b %e %H:%M").to_string()
    } else {
        format!("{} {:>5}", modified.format("%b %e"), modified.year())
    };
    format!("{mode} 1 ftp ftp {size:>12} {date} {name}")
}

#[cfg(test)]
#[path = "proto_tests.rs"]
mod tests;
