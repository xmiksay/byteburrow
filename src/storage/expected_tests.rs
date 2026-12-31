use super::*;
use chrono::Utc;

fn file(id: u128, hash: Option<&[u8]>, size: i64) -> entry::Model {
    let now = Utc::now();
    entry::Model {
        id: Uuid::from_u128(id),
        storage_id: Uuid::from_u128(1),
        user_id: Uuid::from_u128(1),
        group_id: Uuid::from_u128(1),
        parent_id: None,
        path: "in/a.pdf".into(),
        hash: hash.map(<[u8]>::to_vec),
        entry_type: EntryType::File,
        notify: false,
        size,
        modified_at: now,
        created_at: now,
        content_type: None,
    }
}

#[test]
fn only_the_same_file_row_with_the_same_bytes_matches() {
    let row = file(7, Some(b"h1"), 3);
    let expected = Expected::of(&row);
    assert!(row_matches(&row, &expected));
    assert!(!row_matches(&file(8, Some(b"h1"), 3), &expected), "new row");
    assert!(
        !row_matches(&file(7, Some(b"h2"), 3), &expected),
        "replaced"
    );
    assert!(
        !row_matches(&file(7, None, 3), &expected),
        "re-hash pending"
    );
    let dir = entry::Model {
        entry_type: EntryType::Directory,
        ..row.clone()
    };
    assert!(!row_matches(&dir, &expected), "a directory now");
}

#[test]
fn the_disk_must_hold_a_plain_file_of_the_rows_size() {
    let row = file(7, Some(b"h1"), 3);
    let stat = EntryStat {
        entry_type: EntryType::File,
        size: 3,
        modified_at: Utc::now(),
        created_at: None,
    };
    assert!(disk_matches(&row, &stat));
    assert!(!disk_matches(&row, &EntryStat { size: 4, ..stat }));
    let dir = EntryStat {
        entry_type: EntryType::Directory,
        ..stat
    };
    assert!(!disk_matches(&row, &dir));
    assert_eq!(
        match changed() {
            WriteError::Io(e) => e.kind(),
            WriteError::Db(e) => panic!("{e}"),
        },
        io::ErrorKind::PermissionDenied
    );
}

#[test]
fn a_gone_source_is_a_change_only_for_a_conditional_write() {
    let kind = |e: WriteError| match e {
        WriteError::Io(e) => e.kind(),
        WriteError::Db(e) => panic!("{e}"),
    };
    let gone = || WriteError::from(io::Error::from(io::ErrorKind::NotFound));
    let expected = Expected::of(&file(7, Some(b"h1"), 3));
    assert_eq!(
        kind(gone_is_changed(gone(), Some(&expected))),
        io::ErrorKind::PermissionDenied
    );
    assert_eq!(kind(gone_is_changed(gone(), None)), io::ErrorKind::NotFound);
    let other = WriteError::from(io::Error::from(io::ErrorKind::AlreadyExists));
    assert_eq!(
        kind(gone_is_changed(other, Some(&expected))),
        io::ErrorKind::AlreadyExists
    );
}
