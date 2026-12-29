//! The photo listings' `?keyword=&color=` filters and the per-photo
//! analysis (#121): keywords and dominant colours, read from `meta`.

use std::collections::HashMap;

use byteburrow_worker::api::{
    COLORS_CUSTOM_KEY, ColorShare, MAX_KEYWORD_CHARS, is_palette_color, normalize_keyword,
};
use sea_orm::sea_query::{Condition, Expr};
use sea_orm::{
    ColumnTrait, ConnectionTrait, DbBackend, DbErr, EntityTrait, QueryFilter, Statement,
};
use serde::{Deserialize, Serialize};

use crate::entity::meta;
use crate::web::{ApiError, bad_request};

/// `?keyword=&color=` of the photo listings.
#[derive(Debug, Default, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct PhotoFilter {
    /// Only photos whose keywords match every word of this text, each as a
    /// prefix of a stemmed English word (`sun` finds `sunset`, `beaches`
    /// finds `beach`); stopwords and symbols are ignored, and a text of
    /// nothing else is no filter.
    pub keyword: Option<String>,
    /// Only photos with this dominant colour (a palette name, e.g. `blue`).
    pub color: Option<String>,
}

/// Photos whose keywords match the bound tsquery (`$1`), over the GIN
/// expression index `idx_meta_keywords_tsv` (migration 000008).
const KEYWORD_MATCH: &str = r#""photo"."hash" IN (SELECT m.hash FROM meta m
    WHERE meta_keywords_tsv(m.keywords) @@ $1::tsquery)"#;

/// The search lexemes of a text: the stemmed English words
/// `meta_keywords_tsv` indexes, stopwords dropped.
const QUERY_LEXEMES: &str =
    "SELECT lexeme FROM unnest(pg_catalog.to_tsvector('pg_catalog.english'::regconfig, $1))";

impl PhotoFilter {
    /// The SQL condition on `photo.hash`, `None` when nothing filters (no
    /// colour, no keyword with a searchable word); 400 for an unknown colour
    /// or a keyword longer than any stored one can be. A keyword's lexemes
    /// are computed first (one small query), so the listing itself carries
    /// only the plain `IN` match the index serves.
    pub async fn condition<C: ConnectionTrait>(
        &self,
        db: &C,
    ) -> Result<Option<Condition>, ApiError> {
        let (keyword, color) = self.checked()?;
        let mut cond = Condition::all();
        if let Some(keyword) = keyword {
            let rows = db
                .query_all_raw(Statement::from_sql_and_values(
                    DbBackend::Postgres,
                    QUERY_LEXEMES,
                    [keyword.into()],
                ))
                .await?;
            let lexemes = rows
                .iter()
                .map(|r| r.try_get::<String>("", "lexeme"))
                .collect::<Result<Vec<_>, _>>()?;
            if let Some(query) = prefix_query(&lexemes) {
                cond = cond.add(Expr::cust_with_values(KEYWORD_MATCH, [query]));
            }
        }
        if let Some(color) = color {
            let wanted = serde_json::json!({ COLORS_CUSTOM_KEY: [{ "name": color }] });
            cond = cond.add(Expr::cust_with_values(
                r#""photo"."hash" IN (SELECT m.hash FROM meta m WHERE m.custom @> $1)"#,
                [wanted],
            ));
        }
        Ok((!cond.is_empty()).then_some(cond))
    }

    /// The keyword normalised like the stored keywords (`None`: blank or
    /// symbols only) and the colour (`None`: blank), validated.
    fn checked(&self) -> Result<(Option<String>, Option<&str>), ApiError> {
        let keyword = self.keyword.as_deref().unwrap_or_default().trim();
        if keyword.chars().count() > MAX_KEYWORD_CHARS {
            return Err(bad_request(format!(
                "Keyword longer than {MAX_KEYWORD_CHARS} characters"
            )));
        }
        let color = self.color.as_deref().filter(|c| !c.is_empty());
        if let Some(color) = color
            && !is_palette_color(color)
        {
            return Err(bad_request(format!("Unknown colour: {color}")));
        }
        Ok((normalize_keyword(keyword), color))
    }
}

/// A tsquery text matching every lexeme as a prefix (`'sun':* & 'sea':*`),
/// each quoted with its quotes and backslashes doubled; `None` for none.
/// It is bound as a value and cast (`$1::tsquery`), never spliced into SQL.
fn prefix_query(lexemes: &[String]) -> Option<String> {
    let terms: Vec<String> = lexemes
        .iter()
        .map(|l| format!("'{}':*", l.replace('\\', "\\\\").replace('\'', "''")))
        .collect();
    (!terms.is_empty()).then(|| terms.join(" & "))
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
        let filter = |keyword: Option<&str>, color: Option<&str>| PhotoFilter {
            keyword: keyword.map(String::from),
            color: color.map(String::from),
        };
        assert!(filter(None, Some("chartreuse")).checked().is_err());
        let long = "x".repeat(MAX_KEYWORD_CHARS + 1);
        assert!(filter(Some(&long), None).checked().is_err());
        assert_eq!(
            filter(Some("  "), Some("")).checked().unwrap(),
            (None, None)
        );
        assert_eq!(filter(Some("!?"), None).checked().unwrap(), (None, None));
        assert_eq!(
            filter(Some(" Sandy  Beach! "), Some("sky blue"))
                .checked()
                .unwrap(),
            (Some("sandy beach".into()), Some("sky blue"))
        );
    }

    #[test]
    fn the_prefix_query_quotes_every_lexeme() {
        assert_eq!(prefix_query(&[]), None);
        assert_eq!(prefix_query(&["sun".into()]).unwrap(), "'sun':*");
        assert_eq!(
            prefix_query(&["sun".into(), "o'b\\x".into()]).unwrap(),
            "'sun':* & 'o''b\\\\x':*"
        );
    }
}
