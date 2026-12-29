use super::*;

#[test]
fn names_are_trimmed_lowercased_and_shaped_like_ftp_usernames() {
    assert_eq!(
        validate_name("  Office-Printer ").expect("valid"),
        "office-printer"
    );
    assert_eq!(validate_name("scan.1_a").expect("valid"), "scan.1_a");
    assert!(validate_name(&"a".repeat(NAME_MAX_LEN)).is_ok());
    for bad in [
        "",
        "   ",
        "-lead",
        ".lead",
        "with space",
        "žluť",
        "a/b",
        "a:b",
    ] {
        assert!(validate_name(bad).is_err(), "{bad:?} must be refused");
    }
    assert!(validate_name(&"a".repeat(NAME_MAX_LEN + 1)).is_err());
}

#[test]
fn folders_are_normalized_storage_paths() {
    assert_eq!(
        normalize_folder("/scans/office/").expect("valid"),
        "scans/office"
    );
    assert_eq!(normalize_folder("").expect("root"), "");
    assert_eq!(normalize_folder("/").expect("root"), "");
    for bad in [
        "a/../b",
        "..",
        "./a",
        "a//b",
        "a\nb",
        ".byteburrow-upload-x",
    ] {
        assert!(normalize_folder(bad).is_err(), "{bad:?} must be refused");
    }
}

#[test]
fn passwords_are_fixed_length_alphanumerics_and_differ() {
    let a = generate_password().expect("password");
    let b = generate_password().expect("password");
    let a = a.expose_secret();
    assert_eq!(a.len(), PASSWORD_LEN);
    assert!(a.chars().all(|c| c.is_ascii_alphanumeric()));
    assert_ne!(a, b.expose_secret());
}
