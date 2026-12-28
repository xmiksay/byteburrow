//! `byteburrow face list|match|rematch` over the stored face references,
//! using the shared host-side matcher (`crate::face_match`).

use crate::entity::{contact, face_reference};
use crate::face_match::{Exemplar, MatchParams, bytes_to_floats, match_embedding};
use anyhow::{Context, anyhow, bail};
use clap::Subcommand;
use sea_orm::{ActiveModelTrait, DatabaseConnection, EntityTrait, QueryOrder, Set};
use std::collections::HashMap;
use uuid::Uuid;

#[derive(Debug, Subcommand)]
pub enum FaceCommand {
    /// List all face references in the database
    List,
    /// Test face matching: find unconfirmed faces whose best confirmed match
    /// is this contact and assign them to it (unconfirmed).
    Match {
        /// Contact ID to test candidate faces against
        contact_id: Uuid,
        /// Similarity threshold (0.0-1.0). Defaults to the configured
        /// `face_match_threshold`.
        #[arg(short, long)]
        threshold: Option<f32>,
        /// Ambiguity margin: minimum gap to the best *other* contact.
        /// Defaults to the configured `face_match_margin`.
        #[arg(short, long)]
        margin: Option<f32>,
    },
    /// Backfill re-match (#27): re-decide every machine-suggested face
    /// against the current confirmed exemplar pool and sync the affected
    /// files' meta. Does not re-extract faces — stored embeddings are
    /// re-matched. CLI twin of `POST /api/face/rematch`.
    Rematch {
        /// Similarity threshold. Defaults to the configured
        /// `face_match_threshold`.
        #[arg(short, long)]
        threshold: Option<f32>,
        /// Ambiguity margin. Defaults to the configured `face_match_margin`.
        #[arg(short, long)]
        margin: Option<f32>,
    },
}

pub async fn run(command: FaceCommand) -> anyhow::Result<()> {
    let config = super::load_config()?;
    let db = super::connect(&config.database_url, super::CLI_MAX_CONNECTIONS).await?;
    let params = |threshold: Option<f32>, margin: Option<f32>| MatchParams {
        threshold: threshold.unwrap_or(config.face_match_threshold),
        margin: margin.unwrap_or(config.face_match_margin),
    };
    match command {
        FaceCommand::List => list(&db).await,
        FaceCommand::Match {
            contact_id,
            threshold,
            margin,
        } => match_contact(&db, contact_id, params(threshold, margin)).await,
        FaceCommand::Rematch { threshold, margin } => {
            let params = params(threshold, margin);
            println!(
                "Re-matching all machine-suggested faces (threshold {:.2}, margin {:.2})…",
                params.threshold, params.margin
            );
            let outcome = crate::job::rematch_unconfirmed_faces(&db, params, None).await?;
            println!("\nDone: {outcome}");
            Ok(())
        }
    }
}

async fn contact_names(db: &DatabaseConnection) -> anyhow::Result<HashMap<Uuid, String>> {
    let contacts = contact::Entity::find()
        .all(db)
        .await
        .context("listing contacts")?;
    Ok(contacts.into_iter().map(|c| (c.id, c.name)).collect())
}

fn contact_name(names: &HashMap<Uuid, String>, id: Option<Uuid>) -> &str {
    id.and_then(|id| names.get(&id))
        .map(String::as_str)
        .unwrap_or("-")
}

async fn list(db: &DatabaseConnection) -> anyhow::Result<()> {
    let refs = face_reference::Entity::find()
        .order_by_asc(face_reference::Column::Id)
        .all(db)
        .await
        .context("listing face references")?;
    if refs.is_empty() {
        println!("No face references found.");
        return Ok(());
    }
    let names = contact_names(db).await?;

    println!(
        "\n{:<36} {:<66} {:<6} {:<10} {:<20} {:<30} {:<9} Bbox",
        "ID", "Hash", "Face#", "Confirmed", "Contact", "Model", "Embed"
    );
    println!("{}", "-".repeat(191));
    for r in &refs {
        println!(
            "{:<36} {:<66} {:<6} {:<10} {:<20} {:<30} {:<9} {}x{}+{}+{}",
            r.id.to_string(),
            hex::encode(&r.hash),
            r.face_index,
            if r.confirmed { "YES" } else { "no" },
            contact_name(&names, r.contact_id),
            format!("{}@{}", r.model_id, r.model_version),
            format!("{}d", r.dim),
            r.bbox_w,
            r.bbox_h,
            r.bbox_x,
            r.bbox_y,
        );
    }
    println!("\nTotal: {} face references", refs.len());
    Ok(())
}

async fn match_contact(
    db: &DatabaseConnection,
    contact_id: Uuid,
    params: MatchParams,
) -> anyhow::Result<()> {
    let contact = contact::Entity::find_by_id(contact_id)
        .one(db)
        .await
        .context("looking the contact up")?
        .ok_or_else(|| anyhow!("Contact with id={contact_id} not found"))?;

    // All confirmed references (any contact) are the exemplar set the shared
    // matcher ranks each candidate against — this is what makes the CLI agree
    // with the job pipeline. Decode embeddings once for reuse.
    let all_refs = face_reference::Entity::find()
        .all(db)
        .await
        .context("listing face references")?;
    let confirmed: Vec<(Uuid, &face_reference::Model, Vec<f32>)> = all_refs
        .iter()
        .filter(|r| r.confirmed)
        .filter_map(|r| {
            r.contact_id
                .map(|cid| (cid, r, bytes_to_floats(&r.embedding)))
        })
        .collect();
    if !confirmed.iter().any(|(cid, ..)| *cid == contact_id) {
        bail!(
            "No confirmed face references for contact '{}' (id={contact_id})",
            contact.name
        );
    }
    let exemplars: Vec<Exemplar> = confirmed
        .iter()
        .map(|(cid, r, embedding)| Exemplar {
            contact_id: *cid,
            model_id: &r.model_id,
            model_version: &r.model_version,
            embedding,
        })
        .collect();

    println!(
        "Contact: '{}' (id={contact_id}) — {} confirmed exemplar(s) across all contacts",
        contact.name,
        exemplars.len()
    );
    println!(
        "Threshold: {:.2}   Margin: {:.2}\n",
        params.threshold, params.margin
    );

    // Candidates: unconfirmed faces whose best confirmed match is this
    // contact. Pinned rows are human labels (assigned via the API/confirm
    // step) and must never be re-decided by the matcher.
    let mut matches: Vec<(f32, Option<f32>, &face_reference::Model)> = all_refs
        .iter()
        .filter(|r| !r.confirmed && !r.pinned)
        .filter_map(|r| {
            let emb = bytes_to_floats(&r.embedding);
            match_embedding(&emb, &r.model_id, &r.model_version, &exemplars, params)
                .best
                .filter(|m| m.contact_id == contact_id)
                .map(|m| (m.similarity, m.runner_up, r))
        })
        .collect();
    matches.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));

    if matches.is_empty() {
        println!(
            "No unconfirmed faces matched contact '{}' at threshold {:.2} / margin {:.2}",
            contact.name, params.threshold, params.margin
        );
        return Ok(());
    }

    let names = contact_names(db).await?;
    println!(
        "{:<10} {:<10} {:<36} {:<66} {:<6} {:<20}",
        "Similarity", "RunnerUp", "ID", "Hash", "Face#", "Contact"
    );
    println!("{}", "-".repeat(151));
    for (sim, runner_up, r) in &matches {
        println!(
            "{:<10.4} {:<10} {:<36} {:<66} {:<6} {:<20}",
            sim,
            runner_up.map_or_else(|| "-".to_string(), |s| format!("{s:.4}")),
            r.id.to_string(),
            hex::encode(&r.hash),
            r.face_index,
            contact_name(&names, r.contact_id),
        );

        // Assign the contact (unconfirmed). The row stays unpinned: it is a
        // machine suggestion, so a later re-match pass may still re-decide it.
        let mut active: face_reference::ActiveModel = (*r).clone().into();
        active.contact_id = Set(Some(contact_id));
        active.update(db).await.context("assigning the contact")?;
        // Keep the file's per-face contact array in sync (#26/#27).
        crate::job::sync_face_meta(db, &r.hash).await?;
    }
    println!("\n{} matches saved (unconfirmed)", matches.len());
    Ok(())
}
