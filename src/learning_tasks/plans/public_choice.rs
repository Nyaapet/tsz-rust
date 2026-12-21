//! Coalesce identical public selections, never an authorization decision.
//! An in-flight cell is keyed only by catalogue inputs. Private list bindings
//! stay with the caller and are attached before computing its fingerprint.
use super::*;
use crate::question_bank::learning;
use std::sync::Arc;

pub(super) async fn prepare(
    pool: &PgPool,
    mut tx: Tx<'_>,
    auth: &AuthUser,
    input: &PreviewLearningPlan,
    cache: &preview_cache::PreviewCache,
    stamp: &preview_cache::Stamp,
) -> Result<FrozenChoice, AppError> {
    let list = input.wordlist_ids[0];
    let settings = learner(&mut tx, auth).await?;
    let mut access = progress_memberships(&mut tx, auth, list).await?;
    let &(revision, generation) = access.lists.get(&list).ok_or_else(unavailable)?;
    if access.practice_run.is_some() {
        return Err(unavailable());
    }
    let ids: Vec<_> = access.ordered.iter().map(|(_, entry)| *entry).collect();
    if ids.len() > 1000 {
        return Err(invalid("来源超过 1000 个词条，请拆分任务"));
    }
    let count = ids.len() as i64;
    tx.commit().await.map_err(AppError::internal)?;

    // A list with custom words gets its own unshared cell. The ordinary
    // projection below deliberately has no real membership or list IDs.
    let cell = cache.batch(stamp, input, &access)?;
    let bindings = if access.custom.is_empty() {
        let members = std::mem::take(&mut access.members);
        access.lists.clear();
        access.lists.insert(Uuid::nil(), (0, None));
        for (wordlist, entry) in &mut access.ordered {
            *wordlist = Uuid::nil();
            access.members.insert((Uuid::nil(), *entry), Uuid::nil());
        }
        Some(members)
    } else {
        None
    };
    cell.get_or_try_init(|| async {
        let mut snapshot = pool
            .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
            .await
            .map_err(AppError::internal)?;
        let draws = cache.draws(&mut snapshot, stamp, input).await?;
        access.entries =
            crate::lexicon::published::read_learning_snapshot(&mut snapshot, &ids).await?;
        let mut choices = learning::preview_snapshot(
            &mut snapshot,
            &access,
            &settings,
            input.question_type.as_deref() == Some(learning::CHOICE_EN_TO_ZH),
            draws,
        )
        .await?;
        snapshot.commit().await.map_err(AppError::internal)?;
        if bindings.is_some() {
            let key = preview_cache::PublicKey::new(stamp, input);
            if let Err(error) = key
                .save(
                    pool,
                    choices
                        .candidates
                        .iter()
                        .filter_map(|c| c.answer.choice.as_ref()),
                )
                .await
            {
                tracing::warn!(?error, "public draw persistence skipped");
            }
        }
        choices.exclusions.unavailable_entries = ids
            .iter()
            .filter(|id| access.new_learning_publication(id).is_none())
            .count() as i64;
        service::strict_choice_preview(&mut choices, &access, &settings)?;
        if choices.candidates.len() > 2000 {
            return Err(invalid("候选超过 2000 题，请拆分任务"));
        }
        Ok::<_, AppError>(choices)
    })
    .await?;
    let mut choices = match Arc::try_unwrap(cell) {
        Ok(cell) => cell.into_inner().expect("initialized choice projection"),
        Err(cell) => cell.get().expect("initialized choice projection").clone(),
    };
    if let Some(members) = bindings {
        for candidate in &mut choices.candidates {
            let entry = candidate.entry_id.ok_or_else(unavailable)?;
            candidate.source_wordlist_id = list;
            candidate.source_membership_id =
                *members.get(&(list, entry)).ok_or_else(unavailable)?;
            candidate.source_revision = revision;
            candidate.source_public_generation = generation;
        }
        if let Some(choice) = &mut choices.choice_preview {
            for item in &mut choice.unavailable_items {
                item.source_wordlist_id = list;
            }
        }
    }
    Ok((choices, count, settings))
}
