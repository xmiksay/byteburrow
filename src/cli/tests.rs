//! Command-tree parsing and the destructive-command gate.

use super::face::FaceCommand;
use super::migrate::MigrateCommand;
use super::photo::PhotoCommand;
use super::user::UserCommand;
use super::*;
use clap::CommandFactory;
use uuid::Uuid;

fn parse(args: &[&str]) -> Result<Cli, clap::Error> {
    Cli::try_parse_from(std::iter::once("byteburrow").chain(args.iter().copied()))
}

fn command(args: &[&str]) -> Command {
    parse(args)
        .unwrap_or_else(|e| panic!("{args:?} should parse: {e}"))
        .command
        .unwrap_or(Command::Serve)
}

fn migrate(args: &[&str]) -> MigrateCommand {
    let mut full = vec!["migrate"];
    full.extend_from_slice(args);
    match command(&full) {
        Command::Migrate { command } => command.unwrap_or_default(),
        other => panic!("expected migrate, got {other:?}"),
    }
}

#[test]
fn command_tree_is_consistent() {
    Cli::command().debug_assert();
}

#[test]
fn no_subcommand_means_serve() {
    assert!(parse(&[]).expect("parses").command.is_none());
    assert!(matches!(command(&[]), Command::Serve));
    assert!(matches!(command(&["serve"]), Command::Serve));
}

#[test]
fn migrate_defaults_to_up_and_keeps_num() {
    assert!(matches!(migrate(&[]), MigrateCommand::Up { num: None }));
    assert!(matches!(
        migrate(&["up", "--num", "2"]),
        MigrateCommand::Up { num: Some(2) }
    ));
    assert!(matches!(migrate(&["status"]), MigrateCommand::Status));
    assert!(matches!(
        migrate(&["down", "-n", "3", "--yes"]),
        MigrateCommand::Down { num: 3, .. }
    ));
}

#[test]
fn only_data_dropping_migrations_are_gated() {
    assert!(migrate(&["up"]).destructive().is_none());
    assert!(migrate(&["status"]).destructive().is_none());
    for action in ["down", "fresh", "refresh", "reset"] {
        let cmd = migrate(&[action]);
        let (confirm, _) = cmd
            .destructive()
            .unwrap_or_else(|| panic!("{action} must be gated"));
        assert!(!confirm.yes, "{action} without --yes");
        let cmd = migrate(&[action, "--yes"]);
        assert!(cmd.destructive().expect("gated").0.yes, "{action} --yes");
    }
    let cmd = migrate(&["down", "--num", "2"]);
    assert_eq!(
        cmd.destructive().expect("gated").1,
        "roll back the last 2 migration(s)"
    );
}

#[test]
fn every_destructive_command_is_gated_at_the_top() {
    // What `cli::main` checks before dispatching anything.
    let gated = |args: &[&str]| command(args).destructive().map(|(c, _)| c.yes);
    for args in [
        &["fixtures"][..],
        &["migrate", "down"],
        &["migrate", "fresh"],
        &["migrate", "refresh"],
        &["migrate", "reset"],
        &["worker", "revoke", "gpu-box"],
        &["ftp", "revoke", "printer"],
    ] {
        assert_eq!(gated(args), Some(false), "{args:?} must be gated");
        let with_yes: Vec<&str> = args.iter().copied().chain(["--yes"]).collect();
        assert_eq!(gated(&with_yes), Some(true), "{args:?} --yes");
    }
    for args in [
        &[][..],
        &["serve"],
        &["migrate"],
        &["migrate", "up"],
        &["migrate", "status"],
        &["openapi"],
        &["db", "check"],
        &["user", "list"],
        &["face", "list"],
        &["photo", "geocode"],
        &["worker", "list"],
        &["worker", "add", "gpu-box"],
        &["ftp", "list"],
        &[
            "ftp",
            "add",
            "printer",
            "--user",
            "u",
            "--storage",
            "s",
            "--folder",
            "/scans",
        ],
    ] {
        assert_eq!(gated(args), None, "{args:?} must not be gated");
    }
}

#[test]
fn worker_subcommands_parse() {
    use super::worker::WorkerCommand;
    assert!(matches!(
        command(&["worker", "add", "gpu-box"]),
        Command::Worker { command: WorkerCommand::Add { name } } if name == "gpu-box"
    ));
    assert!(matches!(
        command(&["worker", "list"]),
        Command::Worker {
            command: WorkerCommand::List
        }
    ));
    // The token is never an argument: `add` takes only the name.
    assert!(parse(&["worker", "add", "n", "--token", "bbwrk_x"]).is_err());
}

#[test]
fn ftp_add_takes_owner_storage_and_folder_but_never_a_password() {
    use super::ftp::FtpCommand;
    let args = [
        "ftp",
        "add",
        "printer",
        "--user",
        "alice",
        "--storage",
        "home",
    ];
    assert!(parse(&args).is_err(), "--folder is required");
    let full: Vec<&str> = args.iter().copied().chain(["--folder", "scans"]).collect();
    assert!(matches!(
        command(&full),
        Command::Ftp { command: FtpCommand::Add { name, user, storage, folder } }
            if name == "printer" && user == "alice" && storage == "home" && folder == "scans"
    ));
    let with_password: Vec<&str> = full.iter().copied().chain(["--password", "x"]).collect();
    assert!(parse(&with_password).is_err());
}

#[test]
fn user_add_never_takes_a_password() {
    let Command::User {
        command: UserCommand::Add(args),
    } = command(&["user", "add", "-u", "alice", "-n", "Alice A", "--admin"])
    else {
        panic!("expected user add");
    };
    assert_eq!(args.username, "alice");
    assert_eq!(args.name, "Alice A");
    assert!(args.admin && args.enabled);
    assert!(parse(&["user", "add", "-u", "a", "-n", "A", "--password", "x"]).is_err());
    assert!(parse(&["user", "add", "-u", "a", "-n", "A", "-p", "x"]).is_err());
}

#[test]
fn user_add_can_create_a_disabled_user() {
    let enabled = |extra: &[&str]| {
        let mut args = vec!["user", "add", "-u", "a", "-n", "A"];
        args.extend_from_slice(extra);
        match command(&args) {
            Command::User {
                command: UserCommand::Add(args),
            } => args.enabled,
            other => panic!("expected user add, got {other:?}"),
        }
    };
    assert!(enabled(&[]), "enabled by default");
    assert!(enabled(&["--enabled"]), "bare flag still enables");
    assert!(enabled(&["-e", "true"]));
    assert!(!enabled(&["--enabled", "false"]));
    assert!(!enabled(&["-e", "false"]));
}

#[test]
fn user_subcommands_parse() {
    assert!(matches!(
        command(&["user", "list"]),
        Command::User {
            command: UserCommand::List
        }
    ));
    assert!(matches!(
        command(&["user", "delete", "bob"]),
        Command::User { command: UserCommand::Delete { username } } if username == "bob"
    ));
    assert!(matches!(
        command(&["user", "toggle", "bob"]),
        Command::User { command: UserCommand::Toggle { username } } if username == "bob"
    ));
}

#[test]
fn face_subcommands_parse() {
    assert!(matches!(
        command(&["face", "list"]),
        Command::Face {
            command: FaceCommand::List
        }
    ));
    assert!(matches!(
        command(&[
            "face",
            "match",
            "00000000-0000-0000-0000-000000000007",
            "-t",
            "0.9",
            "--margin",
            "0.1"
        ]),
        Command::Face {
            command: FaceCommand::Match {
                contact_id,
                threshold: Some(t),
                margin: Some(m),
            }
        } if contact_id == Uuid::from_u128(7) && t == 0.9 && m == 0.1
    ));
    assert!(matches!(
        command(&["face", "rematch"]),
        Command::Face {
            command: FaceCommand::Rematch {
                threshold: None,
                margin: None
            }
        }
    ));
    assert!(parse(&["face", "match"]).is_err(), "contact id is required");
}

#[test]
fn photo_db_and_openapi_parse() {
    assert!(matches!(
        command(&["photo", "geocode"]),
        Command::Photo {
            command: PhotoCommand::Geocode { limit: 100 }
        }
    ));
    assert!(matches!(
        command(&["photo", "geocode", "--limit", "5"]),
        Command::Photo {
            command: PhotoCommand::Geocode { limit: 5 }
        }
    ));
    assert!(matches!(
        command(&["db", "check"]),
        Command::Db {
            command: db::DbCommand::Check
        }
    ));
    assert!(matches!(command(&["openapi"]), Command::Openapi));
}

#[test]
fn old_binary_spellings_are_gone() {
    for old in [&["test-db"][..], &["face-list"], &["photo-geocode"]] {
        assert!(parse(old).is_err(), "{old:?}");
    }
}

#[test]
fn yes_skips_the_question() {
    let asked = std::cell::Cell::new(false);
    let result = confirm::decide(true, false, "drop", || {
        asked.set(true);
        Ok(String::new())
    });
    assert!(result.is_ok());
    assert!(!asked.get());
}

#[test]
fn without_a_terminal_it_refuses_and_never_asks() {
    let err = confirm::decide(false, false, "drop every table", || {
        panic!("must not prompt without a terminal")
    })
    .expect_err("refuses");
    assert_eq!(
        err.to_string(),
        "refusing to drop every table without --yes"
    );
}

#[test]
fn on_a_terminal_only_yes_confirms() {
    assert!(confirm::decide(false, true, "drop", || Ok("yes\n".into())).is_ok());
    for answer in ["", "\n", "y\n", "no\n", "YES please\n"] {
        assert!(
            confirm::decide(false, true, "drop", || Ok(answer.into())).is_err(),
            "{answer:?}"
        );
    }
    assert!(confirm::decide(false, true, "drop", || Err(std::io::Error::other("eof"))).is_err());
}

#[test]
fn storage_dlna_flag_and_switch_parse() {
    use super::storage::{StorageCommand, Switch};
    let add = |extra: &[&'static str]| {
        let mut args = vec![
            "storage", "add", "media", "--user", "u", "--group", "g", "--path", "/srv",
        ];
        args.extend_from_slice(extra);
        command(&args)
    };
    assert!(matches!(
        add(&["--dlna"]),
        Command::Storage {
            command: StorageCommand::Add { dlna: true, .. }
        }
    ));
    assert!(matches!(
        add(&[]),
        Command::Storage {
            command: StorageCommand::Add { dlna: false, .. }
        }
    ));
    assert!(matches!(
        command(&["storage", "dlna", "media", "off"]),
        Command::Storage { command: StorageCommand::Dlna { storage, state: Switch::Off } }
            if storage == "media"
    ));
    assert!(parse(&["storage", "dlna", "media", "maybe"]).is_err());
}

/// The default log filter keeps libunftp's records (through `ftp::log`)
/// but never the raw FTP username (#129): the `username` key is dropped,
/// and libunftp's spans — whose fields carry the session, username
/// included — stay off.
#[test]
fn the_default_log_filter_keeps_libunftp_records_without_the_username() {
    use std::io::{self, Write};
    use std::sync::{Arc, Mutex};
    use tracing_subscriber::layer::SubscriberExt;

    #[derive(Clone, Default)]
    struct Buf(Arc<Mutex<Vec<u8>>>);
    impl Write for Buf {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().expect("buffer").extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    let buf = Buf::default();
    let writer = buf.clone();
    let filter = tracing_subscriber::EnvFilter::try_new(super::serve::DEFAULT_LOG_FILTER)
        .expect("a valid filter");
    let fmt = tracing_subscriber::fmt::layer()
        .with_ansi(false)
        .with_writer(move || writer.clone());
    let subscriber = tracing_subscriber::registry().with(filter).with(fmt);
    tracing::subscriber::with_default(subscriber, || {
        let logger = slog::Logger::root(
            crate::ftp::log::TracingDrain,
            slog::o!("username" => "hunter2"),
        );
        let span = tracing::info_span!(
            target: "libunftp::server::controlchan::commands::stor",
            "handle",
            session = "Session { username: Some(\"hunter2\") }"
        );
        let _entered = span.enter();
        slog::info!(logger, "STOR: stored a file");
        slog::debug!(logger, "Control channel reply");
    });
    let out = String::from_utf8(buf.0.lock().expect("buffer").clone()).expect("utf-8");
    assert!(out.contains("STOR: stored a file"), "{out}");
    assert!(out.contains(crate::ftp::log::TARGET), "{out}");
    assert!(!out.contains("hunter2"), "{out}");
    assert!(
        !out.contains("Control channel reply"),
        "debug is off: {out}"
    );
}
