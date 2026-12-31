use super::*;
use slog::{RecordLocation, RecordStatic};

/// [`line`] of a record logged from `module` by a logger carrying
/// `values`.
fn line_from(
    module: &'static str,
    msg: fmt::Arguments<'_>,
    values: &OwnedKVList,
) -> Option<String> {
    let location = RecordLocation {
        file: "x.rs",
        line: 1,
        column: 1,
        function: "",
        module,
    };
    let stat = RecordStatic {
        location: &location,
        level: Level::Info,
        tag: "",
    };
    line(&Record::new(&stat, &msg, slog::b!("seq" => 3)), values)
}

#[test]
fn the_pass_handlers_records_are_dropped() {
    let none = OwnedKVList::from(slog::o!());
    let user = "hunter2-typed-as-user";
    assert_eq!(
        line_from(
            PASS_MODULE,
            format_args!("PASS: Failed login attempt for user {user}, reason=bad"),
            &none
        ),
        None
    );
}

#[test]
fn the_username_key_and_the_user_command_are_never_logged() {
    let values = OwnedKVList::from(slog::o!("username" => "hunter2", "trace-id" => "0x1"));
    let control = "libunftp::server::controlchan::control_loop";
    let line = line_from(
        control,
        format_args!("Control connection was closed."),
        &values,
    )
    .expect("kept");
    assert!(!line.contains("hunter2"), "{line}");
    assert!(line.starts_with("Control connection was closed."), "{line}");
    assert!(
        line.contains("trace-id: 0x1") && line.contains("seq: 3"),
        "{line}"
    );

    let user_cmd = format_args!("Control channel event Command(User {{ username: b\"hunter2\" }})");
    assert_eq!(
        line_from("libunftp::server::controlchan::log", user_cmd, &values),
        None
    );
    let other_cmd = format_args!("Control channel event Command(Pwd)");
    assert!(line_from("libunftp::server::controlchan::log", other_cmd, &values).is_some());
}
