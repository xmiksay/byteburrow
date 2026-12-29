use super::*;

fn color(name: &str, share: f64) -> ColorShare {
    ColorShare {
        name: name.into(),
        share,
    }
}

fn result(colors: Vec<ColorShare>, keywords: Option<Vec<&str>>) -> AnalyzeResult {
    AnalyzeResult {
        colors,
        keywords: keywords.map(|k| k.into_iter().map(String::from).collect()),
    }
}

#[test]
fn a_valid_result_passes() {
    let ok = result(
        vec![
            color("blue", 0.41),
            color("sky blue", 0.3),
            color("white", 0.29),
        ],
        Some(vec!["beach", "orange sky"]),
    );
    assert_eq!(ok.validate(), Ok(()));
    assert_eq!(AnalyzeResult::default().validate(), Ok(()));
}

#[test]
fn colours_must_be_known_distinct_and_proportional() {
    for bad in [
        vec![color("chartreuse", 0.5)],
        vec![color("blue", 1.5)],
        vec![color("blue", -0.1)],
        vec![color("blue", f64::NAN)],
        vec![color("blue", 0.4), color("blue", 0.4)],
        vec![color("blue", 0.6), color("red", 0.6)],
        vec![
            color("blue", 0.1),
            color("red", 0.1),
            color("green", 0.1),
            color("white", 0.1),
        ],
    ] {
        assert!(result(bad.clone(), None).validate().is_err(), "{bad:?}");
    }
}

#[test]
fn keywords_must_be_normalised_distinct_and_few() {
    for bad in [
        vec!["Beach"],
        vec![" beach"],
        vec!["sky  blue"],
        vec![""],
        vec!["beach", "beach"],
        vec!["tab\there"],
        vec!["\"sea\""],
        vec!["..."],
        vec!["sea\u{200B}side"],
        vec!["\u{202E}beach"],
        vec!["a<b>"],
    ] {
        assert!(
            result(vec![], Some(bad.clone())).validate().is_err(),
            "{bad:?}"
        );
    }
    let long = "x".repeat(MAX_KEYWORD_CHARS + 1);
    assert!(result(vec![], Some(vec![&long])).validate().is_err());
    let many: Vec<String> = (0..=MAX_KEYWORDS).map(|i| format!("k{i}")).collect();
    let many = AnalyzeResult {
        colors: vec![],
        keywords: Some(many),
    };
    assert!(many.validate().is_err());
}

#[test]
fn keywords_are_normalised_deduplicated_and_capped() {
    let long = "y".repeat(MAX_KEYWORD_CHARS + 1);
    let raw = [
        "  Sunset ",
        "BEACH",
        "beach",
        "",
        "orange\n  sky",
        &long,
        "x\u{7}",
        "\"Sea\"",
        "#beach!",
        "'big dog '",
        "...",
        "\u{1F600}",
        "rock'n'roll",
        "sea\u{200B}side",
        "\u{202E}palm tree\u{202C}",
        "fish & chips",
        "{a|b} < c",
    ];
    assert_eq!(
        normalize_keywords(&raw),
        [
            "sunset",
            "beach",
            "orange sky",
            "sea",
            "big dog",
            "rock'n'roll",
            "seaside",
            "palm tree",
            "fish & chips",
            "ab c"
        ]
    );
    let many: Vec<String> = (0..30).map(|i| format!("k{i}")).collect();
    let kept = normalize_keywords(&many);
    assert_eq!(kept.len(), MAX_KEYWORDS);
    assert_eq!(kept[0], "k0");
}

#[test]
fn the_palette_has_unique_names_and_the_wire_shape_is_stable() {
    for (i, (name, _)) in PALETTE.iter().enumerate() {
        assert!(!PALETTE[..i].iter().any(|(n, _)| n == name), "{name}");
        assert!(is_palette_color(name));
    }
    let wire = serde_json::to_value(result(vec![color("red", 0.5)], None)).unwrap();
    assert_eq!(
        wire,
        serde_json::json!({"colors": [{"name": "red", "share": 0.5}]})
    );
}
