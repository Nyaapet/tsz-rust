use super::{
    phases::{PhaseKind, plan_phases, plan_scoped_phases},
    schedule::{Item, Kind, select_batch},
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
    let phase_candidates: Vec<_> = selected
        .iter()
        .map(|&position| (PhaseKind::from(items[position].kind.wire()), position))
        .collect();
    let selected_kinds: Vec<_> = selected
        .iter()
        .map(|&position| items[position].kind.wire())
        .collect();
    let groups = plan_phases(&phase_candidates, &selected_kinds, selected.len())
        .into_iter()
        .map(|phase| SkillGroup {
            kind: phase.kind.name().into(),
            size: phase.positions.len() as i32,
        })
        .collect();
    let due = selected.iter().filter(|&&i| items[i].due.is_some()).count() as i32;
    SkillPreview {
        legacy_resume_run_id: None,
        frequencies: items
            .iter()
            .map(|i| i.frequency.min(i32::MAX as u32) as i32)
            .collect(),
        goal_count: items
            .iter()
            .flat_map(|x| x.keys())
            .map(|s| s.split(":example:").next().unwrap())
            .collect::<HashSet<_>>()
            .len() as i32,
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
    let (ctx, access, count) = service::plan_sources(tx, auth, &input.wordlist_ids).await?;
    prepare_in_context(tx, auth.subject, input, ctx, access, count).await
}

pub(crate) async fn prepare_in_context(
    tx: &mut Tx<'_>,
    user_id: Uuid,
    input: &PreviewLearningPlan,
    ctx: LearningContext,
    access: crate::learning_tasks::repository::SourceAccess,
    count: i64,
) -> Result<(CandidatePool, i64, LearningContext, SkillPreview), AppError> {
    let config = input
        .skill_config
        .as_ref()
        .ok_or_else(|| invalid("缺少练习配置"))?;
    let sources = access.learning_sources(&ctx.english_variant)?;
    let selections:HashMap<(Uuid,Uuid),_>=sqlx::query_as::<_,(Uuid,Uuid,Json<WordlistMeaningSelection>)>("SELECT wordlist_id,entry_id,meaning_selection FROM wordlist_items WHERE wordlist_id=ANY($1) AND entry_id IS NOT NULL AND meaning_selection IS NOT NULL")
 .bind(&input.wordlist_ids).fetch_all(&mut **tx).await.map_err(AppError::internal)?.into_iter().map(|(l,e,s)|((l,e),s)).collect();
    // Published v3 currently carries percentages without a versioned absolute
    // word count. Keep the neutral band instead of comparing unrelated percentages.
    let index = super::eligibility::inventory(&sources, &ctx, &HashMap::new());
    let mut reasons = index.reasons;
    if config.text && config.question_types.contains(&SkillKind::SingleChoice) {
        // A bound sentence can resolve what the bare-word inventory rejected.
        reasons.remove("needs_context");
    }
    let weak = if let Some(run) = input.weak_from_run_id {
        let keys:Vec<(String,Uuid)>=sqlx::query_as("SELECT weak.key,q.source_membership_id
            FROM learning_questions q
            JOIN learning_runs r ON r.id=q.run_id JOIN learning_tasks t ON t.id=r.task_id
            JOIN learning_skill_slots s ON s.question_id=q.id JOIN learning_answers a ON a.question_id=q.id
            JOIN learning_skill_evidence e ON e.answer_id=a.id
            JOIN wordlist_items i ON i.learning_membership_id=q.source_membership_id AND i.wordlist_id=q.source_wordlist_id
            CROSS JOIN LATERAL unnest(ARRAY[q.unit_key] ||
              CASE WHEN q.answer_snapshot ? 'multi_select' THEN
                  ARRAY(SELECT k||'#single_choice' FROM unnest(e.missed) k)
              ELSE '{}'::text[] END) weak(key)
            WHERE r.id=$1 AND r.user_id=$2 AND r.practice_mode='skill_v1' AND r.state='completed'
            AND t.wordlist_ids=$3 AND e.graded AND NOT e.independent
            AND (q.custom_item_id IS NULL OR (i.item_id=q.custom_item_id AND i.custom_word=q.answer_snapshot->'custom_word'))")
 .bind(run).bind(user_id).bind(&input.wordlist_ids).fetch_all(&mut **tx).await.map_err(AppError::internal)?;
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
    let custom = service::structured_custom(&access);
    let mut unique = HashSet::new();
    for (kind, q, policy) in [
        (Kind::FollowAlong, "", None),
        (
            Kind::Choice,
            choice::CHOICE_EN_TO_ZH,
            Some(choice::STRICT_POLICY),
        ),
        (Kind::Multi, choice::MULTI_SELECT, None),
        (Kind::Spelling, choice::FORM_SPELLING, None),
        (Kind::Translation, super::super::translation::KIND, None),
    ] {
        if !config.question_types.contains(&kind.wire()) {
            continue;
        }
        let mut part = if kind == Kind::FollowAlong {
            let mut result = super::super::plans::mixed_questions::pool(
                tx,
                &access,
                &ctx,
                None,
                None,
                super::super::plans::dto::ExtraQuestions {
                    prepare_multiselect_review: false,
                    follow_along: Some(super::super::plans::dto::FollowAlongMode::MixedV1),
                    translation: None,
                },
            )
            .await?;
            result
                .candidates
                .retain(|candidate| candidate.answer.follow_along.is_some());
            result
        } else if kind == Kind::Translation {
            let mut result = CandidatePool {
                candidates: vec![],
                exclusions: Default::default(),
                practice_supply: Default::default(),
                choice_preview: None,
                choice_failures: Default::default(),
            };
            result.candidates =
                super::super::translation::skill_candidates(tx, &access, &ctx, &selections).await?;
            result
        } else if config.text && matches!(kind, Kind::Choice | Kind::Multi) {
            super::choices::pool(tx, &sources, &ctx, &selections, kind == Kind::Multi).await?
        } else if kind == Kind::Spelling {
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
        if config.text && kind == Kind::Choice {
            let peers = super::custom::choice_peers(&custom, &sources, &ctx, &selections)?;
            for c in &custom {
                if let Some(choice) = super::custom::custom_choice(c, &peers) {
                    part.candidates.push(choice);
                } else {
                    *reasons
                        .entry("insufficient_distractors".into())
                        .or_default() += 1;
                }
            }
        }
        if config.text && kind == Kind::Spelling {
            part.candidates
                .extend(super::spelling::expand(&sources, &ctx, &selections)?);
        }
        if matches!(kind, Kind::Choice | Kind::Multi) {
            for reason in part.choice_failures.values() {
                *reasons.entry(reason.clone()).or_default() += 1;
            }
            if kind == Kind::Choice {
                pool.choice_preview = part.choice_preview;
            }
        } else {
            pool.exclusions = part.exclusions;
        }
        for mut c in part.candidates {
            let mut frequency = 0;
            if (!config.text || (kind == Kind::Spelling && c.answer.form_spelling))
                && let (Some(entry), Some(pos), Some(sense)) = (c.entry_id, c.pos_id, c.sense_id)
            {
                let Some(&rank) = index.eligible.get(&(entry, pos, sense)) else {
                    continue;
                };
                frequency = rank;
                if !allowed(selections.get(&(c.source_wordlist_id, entry)), &c) {
                    *reasons.entry("unselected_meaning".into()).or_default() += 1;
                    continue;
                }
            }
            if weak.as_ref().is_some_and(|set| {
                !set.contains(&(
                    format!("{}#{}", c.unit_key, kind.name()),
                    c.source_membership_id,
                ))
            }) {
                continue;
            }
            if !unique.insert((kind, c.unit_key.clone())) {
                continue;
            }
            let word = c
                .entry_id
                .map_or_else(|| reward_key(&c.unit_key).to_owned(), |v| v.to_string());
            items.push(Item {
                word,
                recognition: recognition(&c, kind),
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
    if config.question_types.contains(&SkillKind::Translation)
        && !items.iter().any(|i| i.kind == Kind::Translation)
    {
        reasons.insert(
            "missing_translation_example".into(),
            (sources.len() + access.custom.len()) as i64,
        );
    }
    if items.len() > 2000 {
        return Err(invalid("可练能力超过 2000 项，请拆分词表"));
    }
    let picked = select_batch(
        &items,
        input.daily_question_count.unwrap_or(20) as usize,
        true,
        config.question_types == [SkillKind::Translation],
    );
    let mut ordered = picked.clone();
    let picked_set: HashSet<_> = ordered.iter().copied().collect();
    ordered.extend((0..items.len()).filter(|i| !picked_set.contains(i)));
    let candidates: Vec<_> = ordered
        .iter()
        .map(|&position| {
            (
                PhaseKind::from(items[position].kind.wire()),
                items[position].word.clone(),
                position,
            )
        })
        .collect();
    let total_limit = input.daily_question_count.unwrap_or(20) as usize;
    let word_limit = super::phases::scoped_word_limit(&config.question_types, total_limit);
    let selected_limit = if word_limit < total_limit {
        total_limit
    } else {
        usize::MAX
    };
    let selected = plan_scoped_phases(&candidates, &config.question_types, word_limit)
        .into_iter()
        .flat_map(|phase| phase.positions)
        .take(selected_limit)
        .collect::<Vec<_>>();
    let preview = summarize(&items, &selected, reasons);
    Ok((pool, count, ctx, preview))
}

fn reward_key(key: &str) -> &str {
    [":frame:", ":form:", ":example:", ":list:"]
        .into_iter()
        .fold(key, |s, part| s.split(part).next().unwrap())
}
pub(super) fn recognition(c: &Candidate, kind: Kind) -> Vec<String> {
    if let Some(m) = &c.answer.multi_select {
        return m
            .options
            .iter()
            .filter(|o| o.correct)
            .map(|o| {
                let s = &o.source;
                let mut k = format!("{}:{}:{}", s.entry_id, s.pos_id, s.sense_id);
                if m.list_scoped {
                    k.push_str(&format!(":list:{}", c.source_wordlist_id));
                }
                k
            })
            .collect();
    }
    if kind == Kind::Choice {
        vec![c.unit_key.split('#').next().unwrap().to_owned()]
    } else {
        vec![]
    }
}
