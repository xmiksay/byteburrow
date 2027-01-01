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
fn only_what_no_worker_in_the_window_announced_is_new() {
    let before = owned(&["image/png", "audio/*"]);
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

#[test]
fn the_default_never_hides_a_new_type() {
    // No worker in the window (the default in effect, say after a
    // narrow-only period lapsed): every announced type is new.
    let jpeg = owned(&["image/jpeg"]);
    assert_eq!(newly_announced(&[], &jpeg), jpeg);
    assert_eq!(newly_announced(&owned(&["image/bmp"]), &jpeg), jpeg);
}

#[test]
fn the_effective_set_falls_back_to_the_default_only_when_none_announced() {
    assert_eq!(or_default(vec![]), owned(&DEFAULT_TYPES));
    assert_eq!(or_default(owned(&["image/bmp"])), owned(&["image/bmp"]));
}
