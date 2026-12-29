//! `byteburrow face list|match|rematch|cluster` over the stored faces, with
//! the same SQL matcher as the queued tasks (`crate::face`).

use crate::entity::{contact, face};
use crate::face::matching::{self, Selection, apply};
use crate::face::{BATCH, FaceSettings};
use crate::face_match::MatchParams;
use anyhow::{Context, anyhow};
use clap::Subcommand;
use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, QueryOrder, QuerySelect};
use std::collections::HashMap;
use uuid::Uuid;

#[derive(Debug, Subcommand)]
pub enum FaceCommand {
    /// List all detected faces
    List,
    /// Preview and assign (as unconfirmed suggestions) the machine-decided
    /// faces whose decision under the active model is this contact.
    Match {
        /// Contact ID to test candidate faces against
        contact_id: Uuid,
        /// Similarity threshold. Defaults to the active model's
        /// (`FACE_MATCH_THRESHOLD`).
        #[arg(short, long)]
        threshold: Option<f32>,
        /// Ambiguity margin. Defaults to the active model's
        /// (`FACE_MATCH_MARGIN`).
        #[arg(short, long)]
        margin: Option<f32>,
    },
    /// Re-decide every machine-suggested face against the confirmed
    /// exemplars, in batches. CLI twin of `POST /api/face/rematch`.
    Rematch {
        #[arg(short, long)]
        threshold: Option<f32>,
        #[arg(short, long)]
        margin: Option<f32>,
    },
    /// Re-cluster the unknown faces now (normally a queued task).
    Cluster,
}

pub async fn run(command: FaceCommand) -> anyhow::Result<()> {
    let config = super::load_config()?;
    let db = super::connect(&config.database_url, super::CLI_MAX_CONNECTIONS).await?;
    let faces = &config.face;
    let params = |threshold: Option<f32>, margin: Option<f32>| MatchParams {
        threshold: threshold.unwrap_or(faces.params.threshold),
        margin: margin.unwrap_or(faces.params.margin),
    };
    match command {
        FaceCommand::List => list(&db).await,
        FaceCommand::Match {
            contact_id,
            threshold,
            margin,
        } => match_contact(&db, faces, contact_id, params(threshold, margin)).await,
        FaceCommand::Rematch { threshold, margin } => {
            let params = params(threshold, margin);
            println!(
                "Re-matching suggestions of {} (threshold {:.3}, margin {:.3})…",
                faces.active.key(),
                params.threshold,
                params.margin
            );
            let outcome = matching::rematch(&db, &faces.active, params, BATCH).await?;
            println!("Done: {outcome}");
            Ok(())
        }
        FaceCommand::Cluster => {
            let outcome =
                crate::face::cluster::cluster(&db, &faces.active, faces.params.threshold, BATCH)
                    .await?;
            println!("Done: {outcome}");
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

/// Print every face, paged by id (keyset, [`BATCH`] rows at a time) so
/// memory stays bounded however many faces there are.
async fn list(db: &DatabaseConnection) -> anyhow::Result<()> {
    let names = contact_names(db).await?;
    let mut after: Option<Uuid> = None;
    let mut total = 0usize;
    loop {
        let mut find = face::Entity::find().order_by_asc(face::Column::Id);
        if let Some(after) = after {
            find = find.filter(face::Column::Id.gt(after));
        }
        let page = find.limit(BATCH).all(db).await.context("listing faces")?;
        let Some(last) = page.last() else { break };
        after = Some(last.id);
        if total == 0 {
            println!(
                "\n{:<36} {:<66} {:<6} {:<10} {:<7} {:<20} Bbox (x,y w×h)",
                "ID", "Hash", "Face#", "State", "Score", "Contact"
            );
            println!("{}", "-".repeat(170));
        }
        total += page.len();
        for f in &page {
            print_face(f, &names);
        }
    }
    if total == 0 {
        println!("No faces found.");
    } else {
        println!("\nTotal: {total} faces");
    }
    Ok(())
}

fn print_face(f: &face::Model, names: &HashMap<Uuid, String>) {
    let state = match (f.confirmed, f.pinned, f.contact_id, f.cluster_id) {
        (true, ..) => "confirmed",
        (false, true, Some(_), _) => "pinned",
        (false, true, None, _) => "dismissed",
        (false, false, Some(_), _) => "suggested",
        (false, false, None, Some(_)) => "clustered",
        (false, false, None, None) => "unknown",
    };
    println!(
        "{:<36} {:<66} {:<6} {:<10} {:<7.3} {:<20} {:.3},{:.3} {:.3}×{:.3}",
        f.id.to_string(),
        hex::encode(&f.hash),
        f.face_index,
        state,
        f.score,
        contact_name(names, f.contact_id),
        f.bbox_x,
        f.bbox_y,
        f.bbox_w,
        f.bbox_h,
    );
}

async fn match_contact(
    db: &DatabaseConnection,
    faces: &FaceSettings,
    contact_id: Uuid,
    params: MatchParams,
) -> anyhow::Result<()> {
    let contact = contact::Entity::find_by_id(contact_id)
        .one(db)
        .await
        .context("looking the contact up")?
        .ok_or_else(|| anyhow!("Contact with id={contact_id} not found"))?;
    println!(
        "Contact: '{}' (id={contact_id}) — model {}, threshold {:.3}, margin {:.3}\n",
        contact.name,
        faces.active.key(),
        params.threshold,
        params.margin
    );
    let mut matched = 0;
    let mut after = None;
    loop {
        let page =
            matching::decisions(db, &faces.active, params, Selection::After(after, BATCH)).await?;
        let Some(last) = page.last() else { break };
        after = Some(last.face_id);
        let mine: Vec<_> = page
            .into_iter()
            .filter(|d| d.decided.is_some_and(|m| m.contact_id == contact_id))
            .collect();
        for d in &mine {
            let m = d.decided.expect("filtered on a decision");
            println!(
                "{:<36} {:<66} similarity {:.4} runner-up {}",
                d.face_id,
                hex::encode(&d.hash),
                m.similarity,
                m.runner_up
                    .map_or_else(|| "-".to_string(), |s| format!("{s:.4}"))
            );
        }
        matched += mine.len();
        apply(db, &mine, false).await?;
    }
    println!("\n{matched} faces match (saved as unconfirmed suggestions)");
    Ok(())
}
