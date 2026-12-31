use super::*;

fn owned(patterns: &[&str]) -> Vec<String> {
    patterns.iter().map(|p| p.to_string()).collect()
}

#[test]
fn patterns_cover_exact_types_and_whole_types_but_never_playlists() {
    let set = owned(&["image/png", "image/svg+xml", "audio/*"]);
    for yes in ["image/png", "image/svg+xml", "audio/flac", "audio/mpeg"] {
        assert!(covers(&set, yes), "{yes}");
    }
    for no in [
        "image/jpeg",
        "model/stl",
        "audio/mpegurl",
        "audio/x-scpls",
        "video/mp4",
    ] {
        assert!(!covers(&set, no), "{no}");
    }
}

#[test]
fn the_default_is_what_a_worker_rendered_before_124() {
    let default = owned(&DEFAULT_TYPES);
    assert!(covers(&default, "image/jpeg") && covers(&default, "audio/flac"));
    assert!(!covers(&default, "image/svg+xml") && !covers(&default, "model/stl"));
    assert!(
        DEFAULT_TYPES
            .iter()
            .all(|t| byteburrow_worker::api::is_type_pattern(t))
    );
}

#[test]
fn like_patterns_take_sql_wildcards_literally() {
    assert_eq!(like_pattern("audio/*"), "audio/%");
    assert_eq!(like_pattern("image/svg+xml"), "image/svg+xml");
    assert_eq!(like_pattern("application/x_y%z"), "application/x\\_y\\%z");
}

#[test]
fn only_what_the_effective_set_missed_is_new() {
    let before = owned(&DEFAULT_TYPES);
    let announced = owned(&[
        "image/png",
        "image/svg+xml",
        "audio/*",
        "audio/flac",
        "model/*",
    ]);
    assert_eq!(
        newly_announced(&before, &announced),
        owned(&["image/svg+xml", "model/*"])
    );
    // A whole type is new unless announced as such.
    assert_eq!(
        newly_announced(&owned(&["image/png"]), &owned(&["image/*"])),
        owned(&["image/*"])
    );
    assert!(newly_announced(&announced, &announced).is_empty());
}
