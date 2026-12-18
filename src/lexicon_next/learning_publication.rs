//! Projects frozen publications for student wordlists and question generation.
use super::{
    assessment_document, dialect_pairs, language, publication_model::NextPublicationSnapshot,
    repository,
};
use crate::{
    error::AppError,
    lexicon::{dto::WordEntryKindV3, normalization::normalize_headword},
    platform::text::key_v1,
};
use serde_json::Value;
use sqlx::{PgPool, Postgres, Transaction};
use std::collections::BTreeSet;
use uuid::Uuid;

#[derive(sqlx::FromRow)]
struct MissingPublication {
    entry_id: Uuid,
    kind: String,
    medium_locale: String,
    publication_id: Uuid,
    revision: i64,
    snapshot: Value,
}

async fn project_missing(
    tx: &mut Transaction<'_, Postgres>,
    from: Uuid,
    through: Uuid,
    limit: i64,
) -> Result<Option<Uuid>, AppError> {
    let publications: Vec<MissingPublication> = sqlx::query_as(
        "SELECT e.id AS entry_id, e.kind, e.medium_locale, p.id AS publication_id, p.revision, p.snapshot
         FROM lexicon_next.entries e
         JOIN LATERAL (
             SELECT id, revision, snapshot FROM lexicon_next.publications
             WHERE entry_id=e.id ORDER BY lifecycle_revision DESC LIMIT 1
         ) p ON true
         WHERE e.id BETWEEN $1 AND $2 AND e.status='published' AND e.target_language='en'
           AND NOT EXISTS (SELECT FROM lexicon_next.test_resource_entries t WHERE t.entry_id=e.id)
           AND NOT EXISTS (SELECT FROM learning_source.reviewed_publications r WHERE r.id=p.id)
         ORDER BY e.id LIMIT $3",
    )
    .bind(from)
    .bind(through)
    .bind(limit)
    .fetch_all(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    let last = publications.last().map(|publication| publication.entry_id);
    for publication in publications {
        let id = publication.entry_id;
        let publication_id = publication.publication_id;
        let mut raw = publication.snapshot;
        if let Some(draft) = raw.get_mut("draft") {
            super::model::strip_legacy_creation_detection(draft);
        }
        let snapshot: NextPublicationSnapshot =
            serde_json::from_value(raw).map_err(AppError::internal)?;
        let pairs = dialect_pairs::project(tx, id, publication.revision, true).await?;
        let doc = assessment_document::project(
            id,
            match publication.kind.as_str() {
                "word" => WordEntryKindV3::Word,
                "phrase" => WordEntryKindV3::Phrase,
                _ => return Err(language::invalid()),
            },
            &publication.medium_locale,
            snapshot,
            &pairs,
        )?;
        let surfaces: BTreeSet<_> = doc
            .forms
            .pos
            .iter()
            .flat_map(|pos| &pos.forms)
            .flat_map(|form| form.regional_variants.variants())
            .filter_map(|variant| {
                normalize_headword(variant.spelling)
                    .ok()
                    .map(|form| form.key)
            })
            .collect();
        sqlx::query("INSERT INTO learning_source.identities(id,next_id) VALUES ($1,$1) ON CONFLICT(next_id) DO NOTHING")
            .bind(id).execute(&mut **tx).await.map_err(AppError::internal)?;
        sqlx::query("INSERT INTO learning_source.reviewed_publications(id,entry_id,snapshot) VALUES ($1,$2,$3)")
            .bind(publication_id).bind(id).bind(serde_json::to_value(doc).map_err(AppError::internal)?)
            .execute(&mut **tx).await.map_err(AppError::internal)?;
        sqlx::query("INSERT INTO learning_source.next_surfaces SELECT $1,unnest($2::text[])")
            .bind(publication_id)
            .bind(surfaces.into_iter().collect::<Vec<_>>())
            .execute(&mut **tx)
            .await
            .map_err(AppError::internal)?;
        index_candidates(tx, id, publication_id).await?;
    }
    Ok(last)
}

/// The caller holds the lexicon-next writer lock. Project in the same transaction as publication.
pub(super) async fn project_current(
    tx: &mut Transaction<'_, Postgres>,
    entry: Uuid,
) -> Result<(), AppError> {
    if project_missing(tx, entry, entry, 1).await?.is_none() {
        // A restore can reactivate a projection after the dictionary changed while it was archived.
        let current: Option<Uuid> = sqlx::query_scalar(
            "SELECT current_publication_id FROM learning_source.next_entries
             WHERE id=$1 AND teaching_eligible",
        )
        .bind(entry)
        .fetch_optional(&mut **tx)
        .await
        .map_err(AppError::internal)?;
        if let Some(publication) = current {
            index_candidates(tx, entry, publication).await?;
        }
    }
    crate::check_ins::publication_changed(tx, entry).await?;
    crate::learning_tasks::plans::refresh_check_in_replacements(tx, entry).await?;
    Ok(())
}

/// Fill the read model for publications created before publication started writing it.
pub async fn backfill_learning_publications(pool: &PgPool) -> Result<(), AppError> {
    let through = Uuid::from_u128(u128::MAX);
    let mut from = Uuid::nil();
    loop {
        let mut tx = pool.begin().await.map_err(AppError::internal)?;
        repository::lock_list_writers(&mut tx).await?;
        let last = project_missing(&mut tx, from, through, 64).await?;
        tx.commit().await.map_err(AppError::internal)?;
        let Some(last) = last else { return Ok(()) };
        // The completed batch is no longer missing, including its last entry.
        from = last;
    }
}

async fn index_candidates(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    publication: Uuid,
) -> Result<(), AppError> {
    for profile in ["BrE", "AmE"] {
        let candidates = crate::question_bank::source::candidates(tx, &[id], "C2", profile).await?;
        insert_candidates(tx, id, publication, profile, &candidates, false).await?;
    }
    sqlx::query("SELECT dictionary.refresh_choice_semantics(dataset_id,source_key) FROM (SELECT DISTINCT d.dataset_id,d.source_key FROM learning_source.next_choice_candidates c JOIN dictionary.entry_contents d ON d.normalized_term=lexicon.question_candidate_key_v1(c.spelling) WHERE c.publication_id=$1) s")
        .bind(publication).execute(&mut **tx).await.map_err(AppError::internal)?;
    Ok(())
}

pub(super) async fn project_private(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    publication: Uuid,
    run: &str,
    snapshot: NextPublicationSnapshot,
) -> Result<(), AppError> {
    let (kind, medium, revision, lifecycle): (String, String, i64, i64) = sqlx::query_as(
        "SELECT kind, medium_locale, revision, lifecycle_revision FROM lexicon_next.entries WHERE id=$1",
    ).bind(id).fetch_one(&mut **tx).await.map_err(AppError::internal)?;
    let kind = match kind.as_str() {
        "word" => WordEntryKindV3::Word,
        "phrase" => WordEntryKindV3::Phrase,
        _ => return Err(language::invalid()),
    };
    let pairs = dialect_pairs::project(tx, id, revision, true).await?;
    let doc = assessment_document::project(id, kind, &medium, snapshot, &pairs)?;
    let source = crate::lexicon::published::CurrentPublication {
        entry_id: id,
        publication_id: publication,
        archive_generation: -lifecycle,
        snapshot: serde_json::to_value(doc).map_err(AppError::internal)?,
        is_next: true,
        teaching_eligible: true,
    };
    sqlx::query("INSERT INTO private_practice.documents(publication_id,entry_id,run_id,snapshot) VALUES($1,$2,$3,$4)")
        .bind(publication).bind(id).bind(run).bind(&source.snapshot).execute(&mut **tx).await.map_err(AppError::internal)?;
    for profile in ["BrE", "AmE"] {
        let projected = crate::question_bank::source::project_documents(
            vec![&source],
            "C2",
            profile,
            &Default::default(),
        )?;
        insert_candidates(tx, id, publication, profile, &projected.regular, true).await?;
    }
    Ok(())
}

async fn insert_candidates(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    publication: Uuid,
    profile: &str,
    candidates: &[crate::question_bank::dto::QuestionCandidate],
    private: bool,
) -> Result<(), AppError> {
    let table = if private {
        "private_practice.candidates"
    } else {
        "learning_source.next_choice_candidates"
    };
    for chunk in candidates.chunks(256) {
        let rows:Vec<_>=chunk.iter().map(|c|serde_json::json!({
                "pos_id":c.source.pos_id,"sense_id":c.source.sense_id,"definition_id":c.source.definition_id,"form_id":c.source.form_id,
                "level":c.level,"part_of_speech":c.part_of_speech,"spelling":c.spelling,"definition":c.definition,
                "accepted_keys":c.accepted_spellings.iter().map(|s|key_v1(s)).collect::<Vec<_>>(),
                "definition_keys":c.other_definitions.iter().chain(std::iter::once(&c.definition)).map(|s|key_v1(s)).collect::<Vec<_>>()
            })).collect();
        sqlx::query(sqlx::AssertSqlSafe(format!("INSERT INTO {table}(publication_id,entry_id,pos_id,sense_id,definition_id,form_id,answer_profile,level,part_of_speech,spelling,definition,accepted_keys,definition_keys)
                SELECT $1,$2,pos_id,sense_id,definition_id,form_id,$3,level,part_of_speech,spelling,definition,accepted_keys,definition_keys FROM jsonb_to_recordset($4) AS r(pos_id uuid,sense_id uuid,definition_id uuid,form_id uuid,level text,part_of_speech text,spelling text,definition text,accepted_keys text[],definition_keys text[]) ON CONFLICT DO NOTHING")))
                .bind(publication).bind(id).bind(profile).bind(sqlx::types::Json(rows)).execute(&mut **tx).await.map_err(AppError::internal)?;
    }
    Ok(())
}
