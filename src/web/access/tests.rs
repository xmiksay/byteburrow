//! Unit tests of `access.rs`.

use super::*;
use sea_orm::sea_query::{PostgresQueryBuilder, Query};

#[test]
fn covers_matches_whole_segments_only() {
    assert!(covers("", "anything/at/all"));
    assert!(covers("docs", "docs"));
    assert!(covers("docs", "docs/a.pdf"));
    assert!(!covers("docs", "docsx/a.pdf"));
    assert!(!covers("docs/a", "docs"));
}

#[test]
fn like_prefix_escapes_wildcards() {
    assert_eq!(like_prefix("docs"), "docs/%");
    assert_eq!(like_prefix("100%_x"), r"100\%\_x/%");
    assert_eq!(like_prefix(r"a\b"), r"a\\b/%");
}

fn scoped(write_root: bool) -> ContentAccess {
    ContentAccess::Scoped {
        full: vec![Uuid::from_u128(1)],
        roots: vec![
            ShareRoot {
                storage_id: Uuid::from_u128(2),
                path: "ro".into(),
                can_write: false,
            },
            ShareRoot {
                storage_id: Uuid::from_u128(2),
                path: "rw".into(),
                can_write: write_root,
            },
        ],
        resolved: RootCache::default(),
    }
}

#[test]
fn write_filter_binds_only_writable_roots() {
    let render = |e: SimpleExpr| {
        Query::select()
            .expr(Expr::val(1))
            .and_where(e)
            .to_string(PostgresQueryBuilder)
    };
    let a = scoped(true);
    let read = render(a.entry_filter(false).expect("scoped"));
    assert!(read.contains("'ro'") && read.contains("'rw/%'"), "{read}");
    let write = render(a.entry_filter(true).expect("scoped"));
    assert!(!write.contains("'ro'") && write.contains("'rw'"), "{write}");
    let none = render(scoped(false).entry_filter(true).expect("scoped"));
    assert!(!none.contains("'rw'"), "{none}");
    let hash = render(
        a.hash_filter(r#""face_reference"."hash""#, false)
            .expect("scoped"),
    );
    assert!(
        hash.starts_with(r#"SELECT 1 WHERE EXISTS (SELECT 1 FROM "entry""#),
        "{hash}"
    );
    assert!(ContentAccess::All.entry_filter(false).is_none());
}
