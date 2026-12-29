//! The photo listings' `?keyword=&color=` filters and the per-photo
//! analysis (#121): keywords and dominant colours, read from `meta`.

use std::collections::HashMap;

use byteburrow_worker::api::{
    COLORS_CUSTOM_KEY, ColorShare, MAX_KEYWORD_CHARS, is_palette_color, normalize_keyword,
};
use sea_orm::sea_query::{Condition, Expr};
use sea_orm::{ColumnTrait, ConnectionTrait, DbErr, EntityTrait, QueryFilter};
use serde::{Deserialize, Serialize};

use crate::entity::meta;
use crate::web::{ApiError, bad_request};

/// `?keyword=&color=` of the photo listings.
#[derive(Debug, Default, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct PhotoFilter {
    /// Only photos whose keywords match this text: English full-text search
    /// (stemmed, every word must match; stopwords and symbols ignored).
    pub keyword: Option<String>,
    /// Only photos with this dominant colour (a palette name, e.g. `blue`).
    pub color: Option<String>,
}

impl PhotoFilter {
    /// The SQL condition on `photo.hash`; 400 for an unknown colour or a
    /// keyword longer than any stored one can be.
    pub(super) fn condition(&self) -> Result<Condition, ApiError> {
        let mut cond = Condition::all();
        let keyword = self.keyword.as_deref().unwrap_or_default().trim();
        if keyword.chars().count() > MAX_KEYWORD_CHARS {
            return Err(bad_request(format!(
                "Keyword longer than {MAX_KEYWORD_CHARS} characters"
            )));
        }
        // Normalised like the stored keywords (blank or symbols only is no
        // filter), then full-text matched with the `english` configuration
        // over the indexed `meta_keywords_tsv` (migration 000008): `beaches`
        // finds `beach`, every word must match. A query of stopwords only
        // parses to an empty tsquery, which filters nothing.
        if let Some(keyword) = normalize_keyword(keyword) {
            cond = cond.add(Expr::cust_with_values(
                r#"(numnode(websearch_to_tsquery('english', $1)) = 0
                   OR "photo"."hash" IN (SELECT m.hash FROM meta m
                     WHERE meta_keywords_tsv(m.keywords) @@ websearch_to_tsquery('english', $1)))"#,
                [keyword],
            ));
        }
        if let Some(color) = self.color.as_deref().filter(|c| !c.is_empty()) {
            if !is_palette_color(color) {
                return Err(bad_request(format!("Unknown colour: {color}")));
            }
            let wanted = serde_json::json!({ COLORS_CUSTOM_KEY: [{ "name": color }] });
            cond = cond.add(Expr::cust_with_values(
                r#""photo"."hash" IN (SELECT m.hash FROM meta m WHERE m.custom @> $1)"#,
                [wanted],
            ));
        }
        Ok(cond)
    }
}

/// A dominant colour of a photo.
#[derive(Debug, Clone, PartialEq, Serialize, utoipa::ToSchema)]
pub struct PhotoColor {
    /// A palette name (`blue`, `sky blue`, …).
    pub name: String,
    /// Its share of the image's pixels, 0..1.
    pub share: f64,
}

/// A photo's keywords and dominant colours.
#[derive(Debug, Default)]
pub(super) struct Analysis {
    pub keywords: Vec<String>,
    pub colors: Vec<PhotoColor>,
}

/// The [`Analysis`] of each of `hashes` that has a `meta` row.
pub(super) async fn analyses<C: ConnectionTrait>(
    db: &C,
    hashes: Vec<Vec<u8>>,
) -> Result<HashMap<Vec<u8>, Analysis>, DbErr> {
    if hashes.is_empty() {
        return Ok(HashMap::new());
    }
    let rows = meta::Entity::find()
        .filter(meta::Column::Hash.is_in(hashes))
        .all(db)
        .await?;
    Ok(rows
        .into_iter()
        .map(|m| {
            let colors = colors(&m.custom);
            (
                m.hash,
                Analysis {
                    keywords: m.keywords,
                    colors,
                },
            )
        })
        .collect())
}

/// `custom.colors` as stored by the `analyze` result; anything else there
/// (an older format) reads as none.
fn colors(custom: &serde_json::Value) -> Vec<PhotoColor> {
    custom
        .get(COLORS_CUSTOM_KEY)
        .cloned()
        .and_then(|v| serde_json::from_value::<Vec<ColorShare>>(v).ok())
        .unwrap_or_default()
        .into_iter()
        .map(|c| PhotoColor {
            name: c.name,
            share: c.share,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn colours_read_from_custom_and_other_shapes_read_as_none() {
        let custom = json!({"colors": [{"name": "blue", "share": 0.5}], "exif": {}});
        assert_eq!(
            colors(&custom),
            [PhotoColor {
                name: "blue".into(),
                share: 0.5
            }]
        );
        assert!(colors(&json!({"colors": {"raw": [], "names": ["red"]}})).is_empty());
        assert!(colors(&json!({})).is_empty());
        assert!(colors(&json!("not an object")).is_empty());
    }

    /// The SPA's swatches (`frontend/src/utils/photoColor.ts`) are a copy
    /// of the worker's palette: same names, anchors and order.
    #[test]
    fn the_spa_palette_matches_the_worker_palette() {
        let ts = include_str!("../../../frontend/src/utils/photoColor.ts");
        let spa: Vec<String> = ts
            .lines()
            .map(str::trim)
            .filter(|l| l.starts_with("['"))
            .map(|l| l.trim_end_matches(',').to_string())
            .collect();
        let worker: Vec<String> = byteburrow_worker::api::PALETTE
            .iter()
            .map(|(name, [r, g, b])| format!("['{name}', '#{r:02x}{g:02x}{b:02x}']"))
            .collect();
        assert_eq!(spa, worker);
    }

    #[test]
    fn an_unknown_colour_is_refused_and_blank_filters_are_ignored() {
        let unknown = PhotoFilter {
            keyword: None,
            color: Some("chartreuse".into()),
        };
        assert!(unknown.condition().is_err());
        let blank = PhotoFilter {
            keyword: Some("  ".into()),
            color: Some(String::new()),
        };
        assert!(blank.condition().unwrap().is_empty());
        let symbols = PhotoFilter {
            keyword: Some("!?".into()),
            color: None,
        };
        assert!(symbols.condition().unwrap().is_empty());
        let both = PhotoFilter {
            keyword: Some("Beach".into()),
            color: Some("sky blue".into()),
        };
        assert_eq!(both.condition().unwrap().len(), 2);
    }
}
