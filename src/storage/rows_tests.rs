use super::*;

#[test]
fn descendants_pattern_escapes_like_wildcards() {
    assert_eq!(descendants_pattern("a/b"), "a/b/%");
    assert_eq!(descendants_pattern("100%_done"), "100\\%\\_done/%");
    assert_eq!(descendants_pattern("back\\slash"), "back\\\\slash/%");
}

#[test]
fn parent_and_norm() {
    assert_eq!(norm("/a/b/"), "a/b");
    assert_eq!(parent_of("a/b/c"), Some("a/b"));
    assert_eq!(parent_of("a"), None);
}

#[test]
fn same_stat_tolerates_db_microsecond_rounding_only() {
    let now = Utc::now();
    let row = entry::Model {
        id: Uuid::from_u128(1),
        storage_id: Uuid::from_u128(1),
        user_id: Uuid::from_u128(1),
        group_id: Uuid::from_u128(1),
        parent_id: None,
        path: "f".into(),
        hash: None,
        entry_type: EntryType::File,
        notify: false,
        size: 10,
        modified_at: now,
        created_at: now,
        content_type: None,
    };
    let stat = EntryStat {
        entry_type: EntryType::File,
        size: 10,
        modified_at: now + chrono::Duration::nanoseconds(400),
        created_at: None,
    };
    assert!(same_stat(&row, &stat));
    assert!(!same_stat(&row, &EntryStat { size: 11, ..stat }));
    assert!(!same_stat(
        &row,
        &EntryStat {
            modified_at: now + chrono::Duration::milliseconds(3),
            ..stat
        }
    ));
}
