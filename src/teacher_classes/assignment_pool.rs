//! One goal contributes at most one primary question. A minimum is per learner,
//! across the whole assignment, including all selected lists.
use super::{
    common::*,
    model::{AssignmentDraft, ClassQuestionType as Kind},
    sources::{self, Scope},
};
use crate::{
    error::AppError,
    learning_tasks::{
        plans::mixed_questions::class_candidates,
        question::{
            self, Candidate,
            structured::{self, MeaningSelections},
        },
        repository,
        skills::{custom, dictation},
        translation,
    },
    question_bank::learning as choice,
};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use uuid::Uuid;

type Options = BTreeMap<Kind, Vec<Candidate>>;
#[derive(Default)]
struct Pool {
    units: Vec<Options>,
    index: BTreeMap<String, usize>,
}
impl Pool {
    fn add(&mut self, kind: Kind, mut c: Candidate) {
        if let Some(opt) = c.answer.choice.as_mut() {
            choice::freeze_options(opt)
        }
        let index = *self.index.entry(c.unit_key.clone()).or_insert_with(|| {
            self.units.push(Options::new());
            self.units.len() - 1
        });
        self.units[index].entry(kind).or_default().push(c);
    }
}

// Upper bound: six kinds. Each follow-along consumes a slot on one sense
// and the entry's single pronunciation. A reassignment can release either.
struct Reservations<'a> {
    edges: BTreeMap<Kind, Vec<usize>>,
    owners: Vec<Option<Kind>>,
    words: &'a [Option<Uuid>],
    spoken: BTreeMap<Uuid, usize>,
}
impl Reservations<'_> {
    fn reserve(
        &mut self,
        kind: Kind,
        moving: Option<usize>,
        visited: &mut BTreeSet<(Kind, Option<Uuid>)>,
    ) -> bool {
        let released = moving
            .filter(|_| kind == Kind::FollowAlong)
            .and_then(|i| self.words[i]);
        if !visited.insert((kind, released)) {
            return false;
        }
        for j in 0..self.edges[&kind].len() {
            let i = self.edges[&kind][j];
            let word = self.words[i];
            if kind == Kind::FollowAlong
                && word.is_some_and(|w| self.spoken.contains_key(&w) && Some(w) != released)
            {
                continue;
            }
            let old = self.owners[i];
            if old == Some(kind) {
                continue;
            }
            // Reserve the entry while moving the previous owner. Otherwise a
            // nested move could claim a second sense of this same pronunciation.
            let claiming = word.filter(|_| kind == Kind::FollowAlong);
            if let Some(w) = claiming {
                self.spoken.insert(w, i);
            }
            if let Some(old) = old
                && !self.reserve(old, Some(i), visited)
            {
                if let Some(w) = claiming {
                    if Some(w) == released {
                        self.spoken
                            .insert(w, moving.expect("a released pronunciation has an owner"));
                    } else {
                        self.spoken.remove(&w);
                    }
                }
                continue;
            }
            if let Some(w) = released
                && released != claiming
            {
                self.spoken.remove(&w);
            }
            self.owners[i] = Some(kind);
            return true;
        }
        false
    }
}

fn allocate(
    options: &[Vec<Kind>],
    words: &[Option<Uuid>],
    kinds: &[Kind],
    minima: &BTreeMap<Kind, i64>,
) -> Vec<Option<Kind>> {
    let mut edges: BTreeMap<_, Vec<_>> = kinds.iter().map(|&k| (k, vec![])).collect();
    for (i, choices) in options.iter().enumerate() {
        for &k in choices {
            edges.get_mut(&k).expect("selected type").push(i)
        }
    }
    for choices in edges.values_mut() {
        choices.sort_by_key(|&i| options[i].len());
    }
    let mut order = kinds.to_vec();
    order.sort_by_key(|k| edges[k].len());
    let mut plan = Reservations {
        edges,
        owners: vec![None; options.len()],
        words,
        spoken: BTreeMap::new(),
    };
    // Reserve hard minima before trying to give each optional kind one turn.
    for required in [true, false] {
        for &k in &order {
            let n = minima.get(&k).copied().unwrap_or(0);
            if (n > 0) != required {
                continue;
            }
            for _ in 0..n.max(1).min(plan.edges[&k].len() as i64) {
                if !plan.reserve(k, None, &mut BTreeSet::new()) {
                    break;
                }
            }
        }
    }
    let mut used = BTreeMap::new();
    for &k in plan.owners.iter().flatten() {
        *used.entry(k).or_insert(0usize) += 1;
    }
    for (i, choices) in options.iter().enumerate() {
        if plan.owners[i].is_some() {
            continue;
        }
        let Some(&k) = choices
            .iter()
            .filter(|&&k| {
                k != Kind::FollowAlong || words[i].is_none_or(|id| !plan.spoken.contains_key(&id))
            })
            .min_by_key(|k| used.get(*k).copied().unwrap_or_default())
        else {
            continue;
        };
        plan.owners[i] = Some(k);
        if k == Kind::FollowAlong
            && let Some(id) = words[i]
        {
            plan.spoken.insert(id, i);
        }
        *used.entry(k).or_default() += 1;
    }
    plan.owners
}

pub(super) async fn prepare(
    tx: &mut Tx<'_>,
    owner: Uuid,
    draft: &AssignmentDraft,
    profiles: &BTreeSet<String>,
) -> Result<(Scope, BTreeMap<String, BTreeSet<Kind>>)> {
    sqlx::query("SELECT id FROM wordlists WHERE id=ANY($1) ORDER BY id FOR SHARE")
        .bind(&draft.wordlist_ids)
        .fetch_all(&mut **tx)
        .await
        .map_err(AppError::internal)?;
    let mut pools = BTreeMap::<String, Pool>::new();
    let mut grants = vec![];
    for &id in &draft.wordlist_ids {
        let grant = sources::grant(tx, owner, id).await?;
        let access = repository::sources_for_owner(tx, owner, &[id]).await?;
        if !access.lists.contains_key(&id) {
            return Err(changed());
        }
        let selections:MeaningSelections=sqlx::query_as::<_, (Uuid,sqlx::types::Json<crate::wordlists::dto::WordlistMeaningSelection>)>(
            "SELECT entry_id,meaning_selection FROM wordlist_items WHERE wordlist_id=$1 AND entry_id IS NOT NULL AND meaning_selection IS NOT NULL"
        ).bind(id).fetch_all(&mut **tx).await.map_err(AppError::internal)?.into_iter()
          .map(|(entry,selection)|((id,entry),selection)).collect();
        let peers: Vec<_> = access
            .custom
            .iter()
            .filter_map(|item| {
                question::custom_candidate(item, grant.revision, grant.public_generation).ok()
            })
            .collect();
        let custom_choices: Vec<_> = if draft.question_types.contains(&Kind::SingleChoice) {
            peers
                .iter()
                .filter_map(|p| custom::custom_choice(p, &peers))
                .collect()
        } else {
            vec![]
        };
        for profile in profiles {
            let pool = pools.entry(profile.clone()).or_default();
            let settings = sources::settings(profile)?;
            let materials = access.learning_sources(&settings.english_variant)?;
            let spellable = if draft.question_types.contains(&Kind::Spelling) {
                structured::configured_pool(
                    tx,
                    &materials,
                    &settings,
                    &peers,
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
                .candidates
            } else {
                vec![]
            };
            for &kind in &draft.question_types {
                let candidates = match kind {
                    Kind::Spelling => spellable.clone(),
                    Kind::Dictation => {
                        dictation::candidates(tx, &materials, &settings, &selections).await?
                    }
                    Kind::Translation => {
                        translation::scoped_candidates(tx, &access, &settings, Some(&selections))
                            .await?
                    }
                    Kind::FollowAlong => {
                        use crate::follow_along::{dto::FollowAlongLocale, source::task_prompts};
                        let readings =
                            question::class_reading_candidates(&materials, &settings, &selections)?;
                        let ids: Vec<_> = readings.iter().filter_map(|c| c.entry_id).collect();
                        let locale = if settings.english_variant == "BrE" {
                            FollowAlongLocale::EnGb
                        } else {
                            FollowAlongLocale::EnUs
                        };
                        let prompts = task_prompts(tx, &ids, locale).await?;
                        readings
                            .iter()
                            .filter_map(|c| {
                                let prompt = prompts.get(&c.entry_id?)?;
                                if Some(prompt.publication_id) != c.publication_id
                                    || !c.form_ids.contains(&prompt.form_id)
                                {
                                    return None;
                                }
                                let mut spoken = c.clone();
                                spoken.answer.follow_along = Some(prompt.clone());
                                spoken.answer.form_spelling = false;
                                spoken.answer.spelling_phonetic = None;
                                Some(spoken)
                            })
                            .collect()
                    }
                    Kind::SingleChoice | Kind::MultiSelect => {
                        class_candidates(
                            tx,
                            &access,
                            &settings,
                            &[kind.legacy().expect("choice kind")],
                        )
                        .await?
                    }
                };
                for c in candidates {
                    pool.add(kind, c)
                }
                if kind == Kind::SingleChoice {
                    for c in &custom_choices {
                        pool.add(kind, c.clone())
                    }
                }
            }
        }
        grants.push(grant);
    }
    let mut goals = BTreeMap::new();
    let mut supply = BTreeMap::new();
    for (profile, pool) in pools {
        let options: Vec<Vec<_>> = pool
            .units
            .iter()
            .map(|u| u.keys().copied().collect())
            .collect();
        supply.insert(profile.clone(), options.iter().flatten().copied().collect());
        let words: Vec<_> = pool
            .units
            .iter()
            .map(|u| {
                u.get(&Kind::FollowAlong)
                    .and_then(|v| v.first())
                    .and_then(|c| c.entry_id)
            })
            .collect();
        let chosen = allocate(
            &options,
            &words,
            &draft.question_types,
            &draft.minimum_counts,
        );
        let mut lanes = BTreeMap::<Kind, VecDeque<_>>::new();
        for (mut unit, kind) in pool.units.into_iter().zip(chosen) {
            let Some(kind) = kind else { continue };
            lanes
                .entry(kind)
                .or_default()
                .push_back(unit.remove(&kind).expect("allocated type"));
        }
        while !lanes.is_empty() {
            lanes.retain(|_, lane| {
                if let Some(candidates) = lane.pop_front() {
                    for c in candidates {
                        sources::add_goal(&mut goals, &profile, c)
                    }
                }
                !lane.is_empty()
            });
        }
    }
    let mut goals: Vec<_> = goals.into_values().collect();
    goals.sort_by_key(|goal| goal.position);
    let digest = super::publish::fingerprint(&(
        &grants,
        goals
            .iter()
            .map(|g| {
                (
                    &g.profile,
                    &g.unit_key,
                    &g.exercise.0,
                    &g.sources,
                    &g.memberships,
                    g.archive_generation,
                )
            })
            .collect::<Vec<_>>(),
    ))?;
    for goal in &mut goals {
        custom::shuffle(&mut goal.exercise.answer)
    }
    Ok((
        Scope {
            grants,
            goals,
            digest,
            deltas: BTreeMap::new(),
        },
        supply,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use Kind::*;
    #[test]
    fn minima_compete_for_distinct_units_before_optional_coverage() {
        let kinds = [SingleChoice, Spelling, MultiSelect];
        let minima = BTreeMap::from([(Spelling, 2), (SingleChoice, 1)]);
        let choices = vec![
            vec![SingleChoice, Spelling],
            vec![SingleChoice, MultiSelect],
            vec![Spelling],
        ];
        assert_eq!(
            allocate(&choices, &[None; 3], &kinds, &minima),
            [Some(Spelling), Some(SingleChoice), Some(Spelling)]
        );
        let only = allocate(&choices[..1], &[None], &kinds, &minima);
        assert_eq!(only.len(), 1);
        assert!(only.contains(&Some(Spelling)) || only.contains(&Some(SingleChoice)));
    }

    #[test]
    fn pronunciation_can_move_to_a_second_sense_but_cannot_count_twice() {
        let word = Some(Uuid::nil());
        let options = [
            vec![FollowAlong, Translation],
            vec![FollowAlong],
            vec![FollowAlong],
        ];
        let selected = allocate(
            &options,
            &[word; 3],
            &[FollowAlong, Translation],
            &BTreeMap::from([(Translation, 1), (FollowAlong, 2)]),
        );
        assert_eq!(selected, [Some(Translation), Some(FollowAlong), None]);
    }

    #[test]
    fn pronunciation_reservation_cannot_be_taken_by_a_nested_reassignment() {
        let a = Some(Uuid::now_v7());
        let b = Some(Uuid::now_v7());
        let words = [a, b, b];
        let picked = allocate(
            &vec![vec![Spelling, FollowAlong]; 3],
            &words,
            &[Spelling, FollowAlong],
            &BTreeMap::from([(Spelling, 1), (FollowAlong, 2)]),
        );
        let spoken: BTreeSet<_> = picked
            .iter()
            .zip(words)
            .filter_map(|(k, w)| (*k == Some(FollowAlong)).then_some(w))
            .collect();
        assert_eq!(spoken, BTreeSet::from([a, b]));
        assert_eq!(picked.iter().filter(|k| **k == Some(Spelling)).count(), 1);
    }
}
