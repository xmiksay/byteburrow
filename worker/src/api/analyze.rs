//! The `analyze` op's contract (#121): an image's dominant colours, named
//! from a fixed palette, and keywords from a vision LLM. Core validates a
//! result with [`AnalyzeResult::validate`] before storing it in `meta`
//! (`keywords`, `custom.colors`).

use serde::{Deserialize, Serialize};

/// Colours + keywords of an image (worker-only, the thumbnail image set).
pub const KIND_ANALYZE: &str = "analyze";

/// The colour names a result may use, each with its sRGB anchor — the
/// former colour-classifier plugin's palette (CSS/X11 anchors). Every
/// anchor is its own nearest neighbour under CIELAB ΔE, so an exact palette
/// colour never gets another name. The names are stored data: renaming one
/// is a data-format change.
pub const PALETTE: [(&str, [u8; 3]); 29] = [
    ("black", [0, 0, 0]),
    ("white", [255, 255, 255]),
    ("gray", [128, 128, 128]),
    ("silver", [192, 192, 192]),
    ("red", [255, 0, 0]),
    ("crimson", [220, 20, 60]),
    ("maroon", [128, 0, 0]),
    ("salmon", [250, 128, 114]),
    ("pink", [255, 192, 203]),
    ("orange", [255, 165, 0]),
    ("brown", [165, 42, 42]),
    ("beige", [245, 245, 220]),
    ("tan", [210, 180, 140]),
    ("gold", [255, 215, 0]),
    ("yellow", [255, 255, 0]),
    ("olive", [128, 128, 0]),
    ("lime", [0, 255, 0]),
    ("green", [0, 128, 0]),
    ("teal", [0, 128, 128]),
    ("turquoise", [64, 224, 208]),
    ("cyan", [0, 255, 255]),
    ("sky blue", [135, 206, 235]),
    ("blue", [0, 0, 255]),
    ("navy", [0, 0, 128]),
    ("indigo", [75, 0, 130]),
    ("purple", [128, 0, 128]),
    ("violet", [238, 130, 238]),
    ("magenta", [255, 0, 255]),
    ("lavender", [230, 230, 250]),
];

/// Whether `name` is a [`PALETTE`] colour.
pub fn is_palette_color(name: &str) -> bool {
    PALETTE.iter().any(|(n, _)| *n == name)
}

/// How many dominant colours a result carries at most.
pub const DOMINANT_COLORS: usize = 3;
/// Most keywords one result may carry.
pub const MAX_KEYWORDS: usize = 20;
/// Longest keyword, in characters; a longer one is dropped, not cut.
pub const MAX_KEYWORD_CHARS: usize = 40;

/// The `meta.custom` key the colours are stored under.
pub const COLORS_CUSTOM_KEY: &str = "colors";

/// One dominant colour: a [`PALETTE`] name and its share of the image's
/// pixels (0..1).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ColorShare {
    pub name: String,
    pub share: f64,
}

/// An `analyze` result. `colors` empty: the content did not decode (core
/// keeps what it stored before, like an unrendered thumbnail). `keywords`
/// `None`: no LLM answer (none configured, a timeout, an HTTP error, an
/// unparseable answer) — the stored keywords are kept; `Some` replaces
/// them.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct AnalyzeResult {
    pub colors: Vec<ColorShare>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keywords: Option<Vec<String>>,
}

/// Room for rounding in the shares' sum.
const SHARE_EPSILON: f64 = 1e-3;

impl AnalyzeResult {
    /// Check the result is within the contract: at most
    /// [`DOMINANT_COLORS`] distinct palette colours with shares in 0..1
    /// summing to at most 1; at most [`MAX_KEYWORDS`] distinct, normalised
    /// keywords ([`normalize_keyword`]).
    pub fn validate(&self) -> Result<(), String> {
        if self.colors.len() > DOMINANT_COLORS {
            return Err(format!("more than {DOMINANT_COLORS} colours"));
        }
        let mut sum = 0.0;
        for (i, c) in self.colors.iter().enumerate() {
            if !is_palette_color(&c.name) {
                return Err(format!("colour {i}: not a palette colour"));
            }
            if !c.share.is_finite() || !(0.0..=1.0).contains(&c.share) {
                return Err(format!("colour {i}: share outside 0..1"));
            }
            if self.colors[..i].iter().any(|o| o.name == c.name) {
                return Err(format!("colour {i}: repeated"));
            }
            sum += c.share;
        }
        if sum > 1.0 + SHARE_EPSILON {
            return Err("colour shares sum over 1".into());
        }
        let Some(keywords) = &self.keywords else {
            return Ok(());
        };
        if keywords.len() > MAX_KEYWORDS {
            return Err(format!("more than {MAX_KEYWORDS} keywords"));
        }
        for (i, k) in keywords.iter().enumerate() {
            if normalize_keyword(k).as_deref() != Some(k.as_str()) {
                return Err(format!("keyword {i}: not normalised"));
            }
            if keywords[..i].contains(k) {
                return Err(format!("keyword {i}: repeated"));
            }
        }
        Ok(())
    }
}

/// Characters a keyword may hold besides letters and digits.
const KEYWORD_PUNCTUATION: &str = " -'&./";

/// A keyword as stored: lowercased; every character but letters, digits
/// and [`KEYWORD_PUNCTUATION`] removed (symbols, emoji, zero-width and
/// bidi format characters); inner whitespace collapsed to one space;
/// anything but letters and digits trimmed from both ends. `None` when that
/// leaves nothing (no letter or digit), when over [`MAX_KEYWORD_CHARS`] or
/// holding a control character.
pub fn normalize_keyword(raw: &str) -> Option<String> {
    if raw.chars().any(|c| c.is_control() && !c.is_whitespace()) {
        return None;
    }
    let kept: String = raw
        .to_lowercase()
        .chars()
        .map(|c| if c.is_whitespace() { ' ' } else { c })
        .filter(|&c| c.is_alphanumeric() || KEYWORD_PUNCTUATION.contains(c))
        .collect();
    let collapsed = kept.split_whitespace().collect::<Vec<_>>().join(" ");
    let k = collapsed.trim_matches(|c: char| !c.is_alphanumeric());
    let ok = !k.is_empty() && k.chars().count() <= MAX_KEYWORD_CHARS;
    ok.then(|| k.to_string())
}

/// The keywords to store from an LLM's list: each normalised, the invalid
/// ones dropped, duplicates removed (first kept), at most [`MAX_KEYWORDS`].
pub fn normalize_keywords<S: AsRef<str>>(raw: &[S]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for k in raw.iter().filter_map(|k| normalize_keyword(k.as_ref())) {
        if out.len() == MAX_KEYWORDS {
            break;
        }
        if !out.contains(&k) {
            out.push(k);
        }
    }
    out
}

#[cfg(test)]
mod tests;
