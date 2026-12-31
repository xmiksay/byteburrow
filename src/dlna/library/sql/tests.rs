use byteburrow_worker::api::PLAYLIST_TYPES;

use super::{Family, media};

const MIGRATION: &str = include_str!("../../../migration/m20261230_000011_dlna_media.rs");

#[test]
fn every_family_excludes_its_playlists() {
    for playlist in PLAYLIST_TYPES {
        let family = match playlist.split('/').next() {
            Some("audio") => Family::Audio,
            _ => Family::Video,
        };
        assert!(
            family.condition().contains(&format!("'{playlist}'")),
            "{playlist}"
        );
    }
    let folder = media("c");
    assert!(
        folder.contains("c.content_type NOT IN ('audio/mpegurl'"),
        "{folder}"
    );
    assert!(!folder.contains("e.content_type"), "{folder}");
}

#[test]
fn family_conditions_are_the_partial_index_predicates() {
    // The planner uses a partial index only for a query condition that
    // implies its predicate: keep both literally the same.
    let flat = MIGRATION.split_whitespace().collect::<Vec<_>>().join(" ");
    // Videos have two indexes (by name, by modification time).
    for (family, indexes) in [(Family::Image, 1), (Family::Audio, 1), (Family::Video, 2)] {
        let predicate = family
            .condition()
            .replace("e.content_type", "content_type")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let clause = format!("WHERE entry_type = 'file' AND {predicate};");
        assert_eq!(flat.matches(&clause).count(), indexes, "{predicate}");
    }
}
