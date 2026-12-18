use super::{
    schedule::{Item, Kind, group_sizes, select_batch},
    *,
};
use crate::{
    auth::extract::AuthUser,
    learning_tasks::{
        dto::LearningContext,
        question::{Candidate, CandidatePool},
        service,
    },
    wordlists::dto::WordlistMeaningSelection,
};
use sqlx::types::Json;
use std::collections::{BTreeMap, HashMap, HashSet};
use uuid::Uuid;

fn allowed(selection: Option<&Json<WordlistMeaningSelection>>, candidate: &Candidate) -> bool {
    selection.is_none_or(|s| {
        Some(s.publication_id) == candidate.publication_id
            && candidate
                .definition_id
                .is_some_and(|id| s.definition_ids.contains(&id))
    })
}

pub(super) fn summarize(
    items: &[Item],
    selected: &[usize],
    exclusions: BTreeMap<String, i64>,
) -> SkillPreview {
    let mut offset = 0;
    let groups = group_sizes(selected, items)
        .into_iter()
        .map(|n| {
            let kind = items[selected[offset]].kind.name().into();
            offset += n;
            SkillGroup {
                kind,
                size: n as i32,
            }
        })
        .collect();
    let due = selected.iter().filter(|&&i| items[i].due.is_some()).count() as i32;
    SkillPreview {
        legacy_resume_run_id: None,
        frequencies: items
            .iter()
            .map(|i| i.frequency.min(i32::MAX as u32) as i32)
            .collect(),
        goal_count: items.iter().map(|x| &x.goal).collect::<HashSet<_>>().len() as i32,
        main_count: selected.len() as i32,
        due_count: due,
        new_count: selected.len() as i32 - due,
        groups,
        exclusions: exclusions
            .into_iter()
            .map(|(reason, count)| SkillExclusion { reason, count })
            .collect(),
    }
}

pub(crate) async fn prepare(
    tx: &mut Tx<'_>,
    auth: &AuthUser,
    input: &PreviewLearningPlan,
) -> Result<(CandidatePool, i64, LearningContext, SkillPreview), AppError> {
    let config = input
        .skill_config
        .as_ref()
        .ok_or_else(|| invalid("缺少练习配置"))?;
    let (ctx, access, count) = service::plan_sources(tx, auth, &input.wordlist_ids).await?;
    let sources = access.learning_sources(&ctx.english_variant)?;
    let selections:HashMap<(Uuid,Uuid),_>=sqlx::query_as::<_,(Uuid,Uuid,Json<WordlistMeaningSelection>)>("SELECT wordlist_id,entry_id,meaning_selection FROM wordlist_items WHERE wordlist_id=ANY($1) AND entry_id IS NOT NULL AND meaning_selection IS NOT NULL")
 .bind(&input.wordlist_ids).fetch_all(&mut **tx).await.map_err(AppError::internal)?.into_iter().map(|(l,e,s)|((l,e),s)).collect();
    // Published v3 currently carries percentages without a versioned absolute
    // word count. Keep the neutral band instead of comparing unrelated percentages.
    let index = super::eligibility::inventory(&sources, &ctx, &HashMap::new());
    let mut reasons = index.reasons;
    let weak = if let Some(run) = input.weak_from_run_id {
        let keys:Vec<(String,Uuid)>=sqlx::query_as("SELECT s.reward_key,q.source_membership_id
            FROM learning_questions q
            JOIN learning_runs r ON r.id=q.run_id JOIN learning_tasks t ON t.id=r.task_id
            JOIN learning_skill_slots s ON s.question_id=q.id JOIN learning_answers a ON a.question_id=q.id
            JOIN learning_skill_evidence e ON e.answer_id=a.id
            JOIN wordlist_items i ON i.learning_membership_id=q.source_membership_id AND i.wordlist_id=q.source_wordlist_id
            WHERE r.id=$1 AND r.user_id=$2 AND r.practice_mode='skill_v1' AND r.state='completed'
            AND t.wordlist_ids=$3 AND NOT e.independent
            AND (q.custom_item_id IS NULL OR (i.item_id=q.custom_item_id AND i.custom_word=q.answer_snapshot->'custom_word'))")
 .bind(run).bind(auth.subject).bind(&input.wordlist_ids).fetch_all(&mut **tx).await.map_err(AppError::internal)?;
        Some(keys.into_iter().collect::<HashSet<_>>())
    } else {
        None
    };
    let mut pool = CandidatePool {
        candidates: vec![],
        exclusions: Default::default(),
        practice_supply: Default::default(),
        choice_preview: None,
        choice_failures: Default::default(),
    };
    let mut items = vec![];
    for (kind, q, policy) in [
        (
            Kind::Choice,
            choice::CHOICE_EN_TO_ZH,
            Some(choice::STRICT_POLICY),
        ),
        (Kind::Spelling, choice::FORM_SPELLING, None),
    ] {
        if !config.question_types.contains(&if kind == Kind::Choice {
            SkillKind::SingleChoice
        } else {
            SkillKind::Spelling
        }) {
            continue;
        }
        let part = if kind == Kind::Spelling {
            use crate::learning_tasks::question::structured;
            structured::configured_pool(
                tx,
                &sources,
                &ctx,
                &service::structured_custom(&access),
                structured::PoolOptions {
                    spelling: true,
                    multiple: false,
                    prepare: false,
                    strict_private: false,
                },
                None,
                Some(&selections),
            )
            .await?
        } else {
            service::candidates_for_sources(
                tx,
                &access,
                &ctx,
                Some(q),
                true,
                policy,
                Default::default(),
            )
            .await?
        };
        if kind == Kind::Choice {
            for reason in part.choice_failures.values() {
                *reasons.entry(reason.clone()).or_default() += 1;
            }
            pool.choice_preview = part.choice_preview;
        } else {
            pool.exclusions = part.exclusions;
        }
        for mut c in part.candidates {
            let mut frequency = 0;
            if let (Some(entry), Some(pos), Some(sense)) = (c.entry_id, c.pos_id, c.sense_id) {
                let Some(&rank) = index.eligible.get(&(entry, pos, sense)) else {
                    continue;
                };
                frequency = rank;
                if !allowed(selections.get(&(c.source_wordlist_id, entry)), &c) {
                    *reasons.entry("unselected_meaning".into()).or_default() += 1;
                    continue;
                }
            }
            if weak
                .as_ref()
                .is_some_and(|set| !set.contains(&(c.unit_key.clone(), c.source_membership_id)))
            {
                continue;
            }
            let word = c
                .entry_id
                .map_or_else(|| c.unit_key.clone(), |v| v.to_string());
            items.push(Item {
                word,
                goal: c.unit_key.clone(),
                kind,
                position: items.len(),
                due: None,
                failed: false,
                frequency,
                seen: false,
                wait: 0,
            });
            c.unit_key.push('#');
            c.unit_key.push_str(kind.name());
            pool.candidates.push(c);
        }
    }
    if items.len() > 2000 {
        return Err(invalid("可练能力超过 2000 项，请拆分词表"));
    }
    let selected = select_batch(
        &items,
        input.daily_question_count.unwrap_or(20) as usize,
        true,
    );
    let preview = summarize(&items, &selected, reasons);
    Ok((pool, count, ctx, preview))
}
