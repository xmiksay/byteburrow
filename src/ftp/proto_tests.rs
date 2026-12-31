use super::*;
use chrono::TimeZone;
use secrecy::ExposeSecret;

fn cmd(line: &str) -> Command {
    parse(line.as_bytes()).expect("a command")
}

#[test]
fn commands_parse_case_insensitively_with_their_argument() {
    assert!(matches!(cmd("user scanner\r\n"), Command::User(u) if u.expose_secret() == "scanner"));
    assert!(matches!(cmd("PASS s3cret\r\n"), Command::Pass(p) if p.expose_secret() == "s3cret"));
    assert!(matches!(cmd("PASS\r\n"), Command::Pass(p) if p.expose_secret().is_empty()));
    assert!(matches!(cmd("STOR  lead.pdf \r\n"), Command::Stor(a) if a == " lead.pdf "));
    assert!(matches!(cmd("Cwd /scans/a b\n"), Command::Cwd(a) if a == "/scans/a b"));
    assert!(matches!(cmd("XPWD\r\n"), Command::Pwd));
    assert!(matches!(cmd("CDUP"), Command::Cdup));
    assert!(matches!(cmd("LIST\r\n"), Command::List(None)));
    assert!(matches!(cmd("NLST -a\r\n"), Command::Nlst(Some(a)) if a == "-a"));
    assert!(matches!(cmd("EPSV ALL\r\n"), Command::Epsv(Some(a)) if a == "ALL"));
    assert!(matches!(cmd("OPTS UTF8 ON\r\n"), Command::Opts(a) if a == "UTF8 ON"));
    assert!(matches!(cmd("TYPE I\r\n"), Command::Type(a) if a == "I"));
    assert!(matches!(cmd("mode S\r\n"), Command::Mode(a) if a == "S"));
    assert!(matches!(cmd("STRU F\r\n"), Command::Stru(a) if a == "F"));
    assert!(matches!(cmd("ALLO 1234 R 512\r\n"), Command::Allo));
    assert!(matches!(cmd("ALLO\r\n"), Command::Allo));
    assert!(matches!(cmd("MODE\r\n"), Command::MissingArgument("MODE")));
    assert!(matches!(cmd("quit\r\n"), Command::Quit));
}

#[test]
fn unsupported_and_malformed_commands() {
    for verb in [
        "RETR", "PORT", "EPRT", "SIZE", "MDTM", "MLSD", "MLST", "APPE", "REST", "RMD", "XRMD",
        "STOU", "SITE", "ABOR", "ACCT", "REIN", "SMNT", "HELP", "STAT", "AUTH", "PBSZ", "PROT",
        "CCC", "LANG", "HOST", "CLNT",
    ] {
        assert!(
            matches!(cmd(&format!("{verb} x\r\n")), Command::Unsupported(v) if v == verb),
            "{verb}"
        );
    }
    assert!(matches!(cmd("STOR\r\n"), Command::MissingArgument("STOR")));
    assert!(matches!(cmd("USER \r\n"), Command::MissingArgument("USER")));
    // Not verb-shaped (a password on its own line): kept out of the logs.
    let odd = cmd("hunter2!\r\n");
    assert_eq!(odd.verb(), "?");
    // Verb-shaped but no known verb (a short all-letter password): `?`.
    for line in ["abcd\r\n", "Abc x\r\n", "XYZ\r\n"] {
        assert!(matches!(cmd(line), Command::Unsupported("?")), "{line:?}");
    }
    assert!(parse(b"\r\n").is_none());
    assert!(parse(b"STOR \xff\r\n").is_none(), "not UTF-8");
}

#[test]
fn credentials_never_show_in_debug_or_verb() {
    let user = cmd("USER hunter2\r\n");
    let pass = cmd("PASS hunter3\r\n");
    for c in [&user, &pass] {
        assert!(!format!("{c:?}").contains("hunter"), "{c:?}");
        assert!(!c.verb().contains("hunter"));
    }
}

#[test]
fn only_session_free_commands_work_before_login() {
    for line in [
        "USER a",
        "PASS b",
        "SYST",
        "FEAT",
        "OPTS UTF8 ON",
        "NOOP",
        "QUIT",
        "RETR x",
    ] {
        assert!(cmd(line).before_login(), "{line}");
    }
    for line in [
        "PWD", "CWD a", "STOR a", "LIST", "PASV", "EPSV", "TYPE I", "MKD a", "MODE S", "STRU F",
        "ALLO 10",
    ] {
        assert!(!cmd(line).before_login(), "{line}");
    }
}

#[test]
fn listing_options_are_skipped() {
    assert_eq!(listing_path(None), None);
    assert_eq!(listing_path(Some("-la")), None);
    assert_eq!(listing_path(Some("-a -l dir")), Some("dir"));
    assert_eq!(listing_path(Some("dir name")), Some("dir name"));
}

#[test]
fn replies_are_formatted_single_and_multi_line() {
    assert_eq!(Reply::new(200, "OK").to_wire(), "200 OK\r\n");
    assert_eq!(
        Reply::new(550, "bad\r\n230 forged").to_wire(),
        "550 bad  230 forged\r\n",
        "no reply line can be injected"
    );
    assert_eq!(
        Reply::multi(211, &["Features:", "EPSV", "UTF8", "End"]).to_wire(),
        "211-Features:\r\n EPSV\r\n UTF8\r\n211 End\r\n"
    );
    assert_eq!(
        Reply::multi(211, &["a", "b"]).to_wire(),
        "211-a\r\n211 b\r\n"
    );
    assert_eq!(quote_path("/a\"b"), "\"/a\"\"b\"");
}

#[test]
fn passive_replies_announce_address_and_port() {
    assert_eq!(
        pasv_reply(Ipv4Addr::new(192, 168, 1, 1), 50001).to_wire(),
        "227 Entering Passive Mode (192,168,1,1,195,81)\r\n"
    );
    assert_eq!(
        epsv_reply(50009).to_wire(),
        "229 Entering Extended Passive Mode (|||50009|)\r\n"
    );
}

#[test]
fn epsv_takes_only_the_control_connections_protocol() {
    let v4: IpAddr = Ipv4Addr::LOCALHOST.into();
    let v6: IpAddr = "::1".parse().expect("v6");
    let mapped: IpAddr = "::ffff:192.168.1.1".parse().expect("mapped");
    let code = |arg, local| epsv_request(Some(arg), local).map_err(|r| r.code);
    assert_eq!(epsv_request(None, v4), Ok(EpsvRequest::Open));
    assert_eq!(code("ALL", v6), Ok(EpsvRequest::All));
    assert_eq!(code(" all ", v4), Ok(EpsvRequest::All));
    assert_eq!(code("1", v4), Ok(EpsvRequest::Open));
    assert_eq!(code("1", mapped), Ok(EpsvRequest::Open));
    assert_eq!(code("2", v6), Ok(EpsvRequest::Open));
    assert_eq!(code("2", v4), Err(522));
    assert_eq!(code("1", v6), Err(522));
    assert_eq!(code("99999999999999999999999", v4), Err(522));
    assert_eq!(code("x", v4), Err(501));
    assert_eq!(code("+1", v4), Err(501));
    let wrong = epsv_request(Some("2"), v4).expect_err("522");
    assert_eq!(
        wrong.to_wire(),
        "522 Network protocol not supported, use (1)\r\n"
    );
    let wrong = epsv_request(Some("1"), v6).expect_err("522");
    assert!(wrong.to_wire().ends_with("use (2)\r\n"));
}

#[test]
fn list_lines_use_the_unix_ls_format() {
    let now = Utc.with_ymd_and_hms(2026, 12, 31, 12, 0, 0).unwrap();
    let recent = Utc.with_ymd_and_hms(2026, 12, 1, 9, 5, 0).unwrap();
    let old = Utc.with_ymd_and_hms(2025, 3, 14, 9, 5, 0).unwrap();
    assert_eq!(
        list_line("scan 1.pdf", false, 1234, recent, now),
        "-rw-r--r-- 1 ftp ftp         1234 Dec  1 09:05 scan 1.pdf"
    );
    assert_eq!(
        list_line("batch", true, 0, old, now),
        "drwxr-xr-x 1 ftp ftp            0 Mar 14  2025 batch"
    );
}
