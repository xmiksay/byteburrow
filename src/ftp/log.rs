//! libunftp's log records (slog) as `tracing` events of target [`TARGET`],
//! without the raw FTP username (#129, ADR 0018 amendment). A client's
//! `USER` argument may be a password typed into the wrong field, so it is
//! never logged — our authenticator logs a login with the drop name only
//! when the name is a drop (`credential::loggable_name`). libunftp names it
//! in three places, all dropped here:
//!
//! - the records of its `PASS` handler (a failed login, a locked-out user);
//! - the `username` key it adds to every later record of the connection;
//! - its debug record of the `USER` command itself.
//!
//! The events are roots (no parent span): libunftp's own spans
//! (`tracing-attributes`, target `libunftp::…`) carry the session's
//! username in their fields and stay off in the default filter.

use std::fmt::{self, Write};

use slog::{Drain, KV, Key, Level, Never, OwnedKVList, Record, Serializer};

/// The target of libunftp's records in the log filter.
pub const TARGET: &str = "byteburrow::ftp::libunftp";

/// libunftp's `PASS` handler: every record of it but a success names the
/// raw username, and our authenticator logs the outcome itself.
const PASS_MODULE: &str = "libunftp::server::controlchan::commands::pass";

/// The slog drain handed to libunftp (`ServerBuilder::logger`).
pub struct TracingDrain;

impl Drain for TracingDrain {
    type Ok = ();
    type Err = Never;

    fn log(&self, record: &Record<'_>, values: &OwnedKVList) -> Result<(), Never> {
        if let Some(line) = line(record, values) {
            emit(record.level(), &line);
        }
        Ok(())
    }
}

/// The text of `record` with its key-values, `None` for a record that
/// names the raw username.
fn line(record: &Record<'_>, values: &OwnedKVList) -> Option<String> {
    if record.module() == PASS_MODULE {
        return None;
    }
    let mut out = KvLine(record.msg().to_string());
    // The logging middleware's `Control channel event Command(User { username: … })`.
    if out.0.contains("User { username") {
        return None;
    }
    values.serialize(record, &mut out).ok()?;
    record.kv().serialize(record, &mut out).ok()?;
    Some(out.0)
}

/// Key-values appended as `, key: value`, the `username` key left out.
struct KvLine(String);

impl Serializer for KvLine {
    fn emit_arguments(&mut self, key: Key, val: &fmt::Arguments<'_>) -> slog::Result {
        if key != "username" {
            write!(self.0, ", {key}: {val}").map_err(|_| slog::Error::Fmt(fmt::Error))?;
        }
        Ok(())
    }
}

fn emit(level: Level, line: &str) {
    macro_rules! event {
        ($level:expr) => {
            tracing::event!(target: TARGET, parent: None, $level, "{line}")
        };
    }
    match level {
        Level::Critical | Level::Error => event!(tracing::Level::ERROR),
        Level::Warning => event!(tracing::Level::WARN),
        Level::Info => event!(tracing::Level::INFO),
        Level::Debug => event!(tracing::Level::DEBUG),
        Level::Trace => event!(tracing::Level::TRACE),
    }
}

#[cfg(test)]
#[path = "log_tests.rs"]
mod tests;
