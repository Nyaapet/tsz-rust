//! Recognition questions for personal practice. Build the truth set from
//! the full publication before intersecting it with learner and list scope.
use super::{AppError, Tx};
use crate::{
    learning_tasks::{
        choice_explanation::decode_publication,
        dto::{LearningContext, LearningUsage},
        question::{
            self, Candidate, CandidatePool, LearningSource,
            structured::{self, MeaningSelections, MultiSelectOption, MultiSelectSnapshot},
        },
        translation,
    },
    lexicon::{
        dto::{AssociationTargetSource, Dialect, WordDefinitionV3, WordSenseV3},
        published::allowed_form_senses,
    },
    lexicon_next::{
        publication_model::NextPublicationSnapshot, sentence_model::NextSentenceTarget,
    },
    platform::text::key_v1,
    question_bank::{
        dto::{BankQuestionContent, BankQuestionOption, QuestionCandidate as Row},
        learning::{ChoiceSnapshot, SKILL_CHOICE, freeze_options},
        list_choices::Pool,
        semantics::meanings_overlap,
    },
    wordlists::dto::WordlistMeaningSelection,
};
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

type Exclusion = &'static str;

struct FrameEvidence<'a> {
    source: &'a LearningSource,
    published: Option<&'a NextPublicationSnapshot>,
    rows: Vec<Row>,
    dialect: Dialect,
    level: &'a str,
}

struct Scope<'a> {
    candidate: &'a Candidate,
    selected: Option<&'a WordlistMeaningSelection>,
    multiple: bool,
}

#[derive(Clone)]
struct ChoiceRoute {
    positive: Vec<Row>,
    usage: Option<LearningUsage>,
    translation: Option<String>,
    id: Uuid,
    list_scoped: bool,
    form: Uuid,
}

fn binding(d: &WordDefinitionV3) -> (Uuid, Option<Uuid>) {
    match d {
        WordDefinitionV3::ZhDefinition {
            id,
            grammar_structure_id,
            ..
        }
        | WordDefinitionV3::ZhSentence {
            id,
            grammar_structure_id,
            ..
        }
        | WordDefinitionV3::EnDefinition {
            id,
            grammar_structure_id,
            ..
        }
        | WordDefinitionV3::EnSentence {
            id,
            grammar_structure_id,
            ..
        } => (*id, *grammar_structure_id),
    }
}

impl FrameEvidence<'_> {
    fn senses(&self) -> impl Iterator<Item = &WordSenseV3> {
        self.source
            .content
            .meanings
            .pos
            .iter()
            .flat_map(|p| &p.senses)
    }
    fn sense(&self, id: Uuid) -> Option<&WordSenseV3> {
        self.senses().find(|s| s.id == id)
    }
    fn distinct(&self, a: &Row, b: &Row) -> bool {
        let (Some(x), Some(y)) = (self.sense(a.source.sense_id), self.sense(b.source.sense_id))
        else {
            return false;
        };
        let synonyms = |p: &WordSenseV3, q: &WordSenseV3| {
            p.relations.iter().any(|r| {
                r.relation == "synonym" && r.bound_target() == Some((self.source.entry_id, q.id))
            })
        };
        x.id != y.id
            && !meanings_overlap(&a.definition, &b.definition)
            && !synonyms(x, y)
            && !synonyms(y, x)
            && structured::english_glosses(x, self.dialect)
                .is_disjoint(&structured::english_glosses(y, self.dialect))
    }

    fn sentence(&self, target: &Row) -> Option<ChoiceRoute> {
        let publication = self.published?;
        let source = &target.source;
        let ids = publication
            .draft
            .senses
            .iter()
            .find(|s| s.id == source.sense_id)?
            .sentence_ids
            .as_ref()?;
        let locale = if self.dialect == Dialect::Uk {
            "en-GB"
        } else {
            "en-US"
        };
        let forms = [(source.form_id, self.dialect, true, target.spelling.clone())];
        ids.iter().find_map(|id| {
            let variants = &publication
                .sentence_resources
                .iter()
                .find(|s| s.id == *id)?
                .draft
                .variants;
            [locale, "en"].into_iter().find_map(|language| {
                let v = variants.iter().find(|v| v.locale == language)?;
                let text = v.content.text();
                if !structured::within_level(&v.level, self.level)
                    || !question::english_spelling(text)
                    || key_v1(text.trim_end_matches(['.', '?', '!'])) == key_v1(&target.spelling)
                {
                    return None;
                }
                // A past tense and participle may have identical spelling. Bind
                // the published link before locating the complete surface.
                let linked_form =
                    v.associations
                        .iter()
                        .flatten()
                        .find_map(|link| match &link.target {
                            NextSentenceTarget::Linked {
                                target_entry_id,
                                target_pos_id,
                                target_sense_id,
                                target_form_id,
                                target_source,
                                ..
                            } if *target_entry_id == source.entry_id
                                && *target_source != Some(AssociationTargetSource::V3)
                                && *target_pos_id == source.pos_id
                                && *target_sense_id == source.sense_id =>
                            {
                                Some(*target_form_id)
                            }
                            _ => None,
                        });
                let (form, usage) = structured::locate_usage(
                    self.source,
                    source,
                    self.dialect,
                    text,
                    None,
                    false,
                    linked_form,
                )?;
                // A different resource ID can still carry the same example. Do
                // not disregard its owner merely because it is above level.
                let normalized = key_v1(text);
                if publication
                    .draft
                    .senses
                    .iter()
                    .filter(|s| s.id != source.sense_id)
                    .any(|sense| {
                        publication
                            .sentence_resources
                            .iter()
                            .filter(|sr| {
                                sense
                                    .sentence_ids
                                    .as_ref()
                                    .is_some_and(|ids| ids.contains(&sr.id))
                            })
                            .flat_map(|sr| &sr.draft.variants)
                            .any(|other| {
                                (other.locale == locale || other.locale == "en")
                                    && key_v1(other.content.text()) == normalized
                            })
                    })
                {
                    return None;
                }
                for link in v.associations.iter().flatten() {
                    let overlaps = link
                        .source_segments
                        .iter()
                        .any(|r| r.start < usage.highlight_end && usage.highlight_start < r.end);
                    match &link.target {
                        NextSentenceTarget::Linked {
                            target_entry_id,
                            target_pos_id,
                            target_sense_id,
                            target_form_id,
                            target_source,
                            ..
                        } if *target_entry_id == source.entry_id
                            && *target_source != Some(AssociationTargetSource::V3) =>
                        {
                            let [r] = link.source_segments.as_slice() else {
                                return None;
                            };
                            if *target_pos_id != source.pos_id
                                || *target_sense_id != source.sense_id
                                || *target_form_id != form
                                || (r.start, r.end) != (usage.highlight_start, usage.highlight_end)
                                || !text
                                    .chars()
                                    .skip(r.start)
                                    .take(r.end - r.start)
                                    .eq(r.surface.chars())
                            {
                                return None;
                            }
                        }
                        _ if overlaps => return None,
                        _ => {}
                    }
                }
                Some(ChoiceRoute {
                    positive: vec![target.clone()],
                    id: *id,
                    form,
                    list_scoped: false,
                    usage: Some(usage),
                    translation: translation::chinese_clue(v, &forms, self.level).map(|c| c.text),
                })
            })
        })
    }

    fn structure(&self, target: &Row, multiple: bool) -> Option<ChoiceRoute> {
        let source = &target.source;
        let content = &self.source.content;
        let current = self.sense(source.sense_id)?;
        let id = current
            .definitions
            .iter()
            .map(binding)
            .find(|(d, _)| *d == source.definition_id)?
            .1?;
        let pos = content
            .forms
            .pos
            .iter()
            .find(|p| p.pos_id == source.pos_id)?;
        let meanings = content
            .meanings
            .pos
            .iter()
            .find(|p| p.pos_id == source.pos_id)?;
        let variants = &meanings
            .grammar_structures
            .iter()
            .find(|g| g.id == id)?
            .variants;
        let text = variants
            .iter()
            .find(|v| v.dialect == self.dialect)
            .or_else(|| variants.iter().find(|v| v.dialect == Dialect::Common))?
            .content
            .text()
            .trim();
        if !multiple && text.contains('/') {
            return None;
        }
        let (form, usage) = structured::locate_usage(
            self.source,
            source,
            self.dialect,
            text,
            Some(id),
            multiple,
            None,
        )?;
        let mut chars = usage.text.chars();
        let before: String = chars.by_ref().take(usage.highlight_start).collect();
        let after: String = chars
            .skip(usage.highlight_end - usage.highlight_start)
            .collect();
        let neutral = structured::neutral_context(&before, &after);
        let mut supporting = HashSet::new();
        let mut equivalent_structures = HashSet::new();
        // Duplicate grammar records with the same visible text support the
        // same answers. An unbound or filtered definition cannot narrow a
        // neutral frame that shows only the word and grammatical placeholders.
        let text_key = key_v1(&usage.text);
        for m in &content.meanings.pos {
            let same: HashSet<_> = m
                .grammar_structures
                .iter()
                .filter(|g| {
                    g.id == id
                        || g.variants.iter().any(|v| {
                            (v.dialect == Dialect::Common || v.dialect == self.dialect)
                                && v.content.text().split(" / ").any(|s| key_v1(s) == text_key)
                        })
                })
                .map(|g| g.id)
                .collect();
            for s in &m.senses {
                if s.definitions
                    .iter()
                    .map(binding)
                    .any(|(_, g)| g.is_some_and(|id| same.contains(&id)))
                {
                    supporting.insert(s.id);
                }
            }
            if m.pos_id == source.pos_id {
                equivalent_structures = same;
            }
        }
        if neutral {
            if content
                .meanings
                .pos
                .iter()
                .any(|p| p.pos_id != source.pos_id && !p.senses.is_empty())
            {
                return None;
            }
            supporting.extend(allowed_form_senses(pos, &content.meanings, form).map(|s| s.id));
        }
        if (multiple && !(2..=3).contains(&supporting.len()))
            || (!multiple && supporting.len() != 1)
        {
            return None;
        }
        let mut positive = vec![target.clone()];
        for s in &meanings.senses {
            if !supporting.contains(&s.id) {
                continue;
            }
            if s.depends_on_context
                || !allowed_form_senses(pos, &content.meanings, form).any(|a| a.id == s.id)
            {
                return None;
            }
            if s.id == current.id {
                continue;
            }
            let row = self.rows.iter().find(|r| {
                r.source.sense_id == s.id
                    && r.spelling == target.spelling
                    && s.definitions.iter().map(binding).any(|(definition, g)| {
                        definition == r.source.definition_id
                            && g.is_some_and(|id| equivalent_structures.contains(&id))
                    })
            })?;
            positive.push(row.clone());
        }
        (positive.len() == supporting.len()).then_some(ChoiceRoute {
            positive,
            usage: Some(usage),
            id,
            form,
            list_scoped: false,
            translation: None,
        })
    }
}

fn resolve_prompt(frame: &FrameEvidence<'_>, scope: &Scope<'_>) -> Result<ChoiceRoute, Exclusion> {
    let c = scope.candidate;
    let selected = scope.selected;
    if selected.is_some_and(|s| s.publication_id != frame.source.publication_id) {
        return Err("target_ineligible");
    }
    let mut targets: Vec<_> = frame
        .rows
        .iter()
        .filter(|r| {
            Some(r.source.sense_id) == c.sense_id
                && c.form_ids.contains(&r.source.form_id)
                && selected.is_none_or(|s| s.definition_ids.contains(&r.source.definition_id))
                && !c
                    .answer
                    .keys
                    .iter()
                    .any(|k| question::leaks(&r.definition, k))
        })
        .collect();
    targets.sort_by_key(|r| {
        (
            r.level == "Pre-A1",
            r.definition.chars().count(),
            r.source.definition_id,
        )
    });
    let target = *targets.first().ok_or(if selected.is_some() {
        "unselected_meaning"
    } else {
        "target_ineligible"
    })?;
    let sense = frame
        .sense(target.source.sense_id)
        .ok_or("target_ineligible")?;
    if scope.multiple
        && let Some(selection) = selected
    {
        if !(2..=3).contains(&selection.definition_ids.len()) {
            return Err("insufficient_correct_options");
        }
        let mut positive = vec![target.clone()];
        for id in &selection.definition_ids {
            if *id == target.source.definition_id {
                continue;
            }
            let row = frame
                .rows
                .iter()
                .find(|r| r.source.definition_id == *id && r.spelling == target.spelling)
                .ok_or("target_ineligible")?;
            positive.push(row.clone());
        }
        if positive.iter().any(|r| {
            frame
                .sense(r.source.sense_id)
                .is_none_or(|s| s.depends_on_context)
        }) {
            return Err("needs_context");
        }
        return Ok(ChoiceRoute {
            positive,
            usage: Some(LearningUsage {
                text: target.spelling.clone(),
                highlight_start: 0,
                highlight_end: target.spelling.chars().count(),
                is_sentence: None,
            }),
            id: c.source_membership_id,
            list_scoped: true,
            form: target.source.form_id,
            translation: None,
        });
    }
    if !sense.depends_on_context
        && let Some(route) = targets
            .iter()
            .find_map(|r| frame.structure(r, scope.multiple))
    {
        return Ok(route);
    }
    if scope.multiple {
        return Err("missing_structure");
    }
    if !sense.depends_on_context && frame.senses().count() == 1 {
        return Ok(ChoiceRoute {
            positive: vec![target.clone()],
            usage: None,
            id: target.source.definition_id,
            form: target.source.form_id,
            list_scoped: false,
            translation: None,
        });
    }
    targets
        .iter()
        .find_map(|r| frame.sentence(r))
        .ok_or("needs_context")
}

fn freeze(c: &mut Candidate, route: ChoiceRoute, wrong: Vec<Row>, ctx: &LearningContext) {
    let target = &route.positive[0];
    c.definition_id = Some(target.source.definition_id);
    c.prompt.definition.clone_from(&target.definition);
    c.answer.wordlist_fallback = false;
    if !c.form_ids.contains(&route.form) {
        c.form_ids.push(route.form);
    }
    if route.list_scoped {
        c.unit_key
            .push_str(&format!(":list:{}", c.source_wordlist_id));
    }
    fill_options(&mut c.answer, route, wrong, ctx);
}

fn fill_options(
    answer: &mut question::AnswerSnapshot,
    route: ChoiceRoute,
    wrong: Vec<Row>,
    ctx: &LearningContext,
) {
    let target = &route.positive[0];
    let rows = route.positive.iter().chain(&wrong).enumerate();
    if route.positive.len() > 1 {
        let usage = route
            .usage
            .expect("multi-select has a frame or an explicit membership");
        answer.multi_select = Some(MultiSelectSnapshot {
            list_scoped: route.list_scoped,
            structure_id: route.id,
            prompt: usage.text,
            highlight_start: usage.highlight_start,
            highlight_end: usage.highlight_end,
            evidence: None,
            options: rows
                .map(|(i, row)| MultiSelectOption {
                    source: row.source.clone(),
                    option_id: i.to_string(),
                    definition: row.definition.clone(),
                    correct: i < route.positive.len(),
                })
                .collect(),
        });
    } else {
        let options = rows
            .map(|(i, r)| BankQuestionOption {
                option_id: ["A", "B", "C", "D"][i].into(),
                candidate: r.clone(),
                explanation: format!("{}：{}", r.spelling, r.definition),
            })
            .collect();
        let mut choice = ChoiceSnapshot {
            deferred: false,
            question_id: route.id,
            revision: 1,
            usage: route.usage,
            usage_translation: route.translation,
            strategy_version: Some(SKILL_CHOICE.into()),
            supplemental_entries: vec![],
            options: vec![],
            correct_option_id: String::new(),
            content: BankQuestionContent {
                target: target.clone(),
                prompt: target.definition.clone(),
                options,
                question_level: ctx.cefr_level.clone(),
                answer_profile: ctx.english_variant.clone(),
                correct_option_id: "A".into(),
                explanation: target.definition.clone(),
                concerns: vec![],
            },
        };
        freeze_options(&mut choice);
        answer.choice = Some(choice);
    }
}

pub(super) async fn pool(
    tx: &mut Tx<'_>,
    sources: &[LearningSource],
    ctx: &LearningContext,
    selections: &MeaningSelections,
    multiple: bool,
) -> Result<CandidatePool, AppError> {
    let mut result = question::build_with_policy(&[], ctx, false, true)?;
    if sources.is_empty() {
        return Ok(result);
    }
    let mut catalogue = Pool::for_skills(tx, sources, ctx, selections).await?;
    let policy = if multiple && catalogue.private_skill() {
        structured::curated::Policy::load(tx).await?
    } else {
        Default::default()
    };
    let mut publications = HashMap::new();
    if !multiple {
        let ids: Vec<_> = sources.iter().map(|s| s.publication_id).collect();
        let rows: Vec<(Uuid, serde_json::Value)> = sqlx::query_as(
            "SELECT id,snapshot FROM lexicon_next.publications WHERE id=ANY($1)
             AND jsonb_array_length(snapshot->'sentence_resources') > 0",
        )
        .bind(ids)
        .fetch_all(&mut **tx)
        .await
        .map_err(AppError::internal)?;
        for (id, raw) in rows {
            publications.insert(id, decode_publication(raw)?);
        }
    }
    let dialect = if ctx.english_variant == "BrE" {
        Dialect::Uk
    } else {
        Dialect::Us
    };
    let mut covered = HashSet::new();
    for source in sources {
        let frame = FrameEvidence {
            source,
            published: publications.get(&source.publication_id),
            rows: catalogue.skill_targets(source),
            dialect,
            level: &ctx.cefr_level,
        };
        let selected = selections
            .get(&(source.wordlist_id, source.entry_id))
            .map(|s| &s.0);
        let list = (multiple && selected.is_some()).then_some(source.wordlist_id);
        for mut c in
            question::build_with_policy(std::slice::from_ref(source), ctx, false, true)?.candidates
        {
            let key = |sense| (source.entry_id, sense, list);
            if c.sense_id.is_some_and(|id| covered.contains(&key(id))) {
                continue;
            }
            let scope = Scope {
                candidate: &c,
                selected,
                multiple,
            };
            let route = match resolve_prompt(&frame, &scope) {
                Ok(route) => route,
                Err(reason) => {
                    result.choice_failures.insert(c.unit_key, reason.into());
                    continue;
                }
            };
            if route
                .positive
                .iter()
                .enumerate()
                .any(|(i, r)| route.positive[..i].iter().any(|p| !frame.distinct(p, r)))
            {
                result
                    .choice_failures
                    .insert(c.unit_key, "overlapping_correct_options".into());
                continue;
            }
            let mut siblings = HashSet::new();
            if route
                .usage
                .as_ref()
                .is_some_and(|u| u.is_sentence == Some(true))
            {
                siblings.extend(
                    frame
                        .rows
                        .iter()
                        .filter(|s| frame.distinct(&route.positive[0], s))
                        .map(|s| s.source.definition_id),
                );
            }
            match catalogue
                .skill_draw(
                    tx,
                    source.wordlist_id,
                    ctx,
                    &route.positive,
                    &siblings,
                    source.membership_id,
                )
                .await?
            {
                Err(reason) => {
                    result.choice_failures.insert(c.unit_key, reason.into());
                }
                Ok(wrong) => {
                    let goals: Vec<_> = route
                        .positive
                        .iter()
                        .map(|r| key(r.source.sense_id))
                        .collect();
                    freeze(&mut c, route, wrong, ctx);
                    if c.answer
                        .multi_select
                        .as_ref()
                        .is_some_and(|multi| !policy.allows(multi, true))
                    {
                        result
                            .choice_failures
                            .insert(c.unit_key, "insufficient_distractors".into());
                        continue;
                    }
                    covered.extend(goals);
                    result.choice_failures.remove(&c.unit_key);
                    result.candidates.push(c);
                }
            }
        }
    }
    Ok(result)
}

/// Redraw only during creation of a new run. The caller has authorized and
/// locked the source memberships. A retry of start returns the issued snapshot.
pub(super) async fn refresh_run(
    tx: &mut Tx<'_>,
    run: Uuid,
    settings: &serde_json::Value,
) -> Result<(), AppError> {
    use crate::learning_tasks::{adaptive::material, repository::conflict};
    use sqlx::types::Json;
    #[derive(sqlx::FromRow)]
    struct Issued {
        id: Uuid,
        source_wordlist_id: Uuid,
        answer_snapshot: Json<question::AnswerSnapshot>,
        material_history: Vec<Vec<u8>>,
    }
    let questions:Vec<Issued>=sqlx::query_as(
        "SELECT q.id,q.source_wordlist_id,q.answer_snapshot,g.material_history
         FROM learning_questions q JOIN learning_skill_goals g ON g.unit_id=q.cycle_unit_id
         WHERE q.run_id=$1 AND g.skill IN ('single_choice','multi_select')
           AND (q.answer_snapshot#>>'{choice,strategy_version}'=$2 OR q.answer_snapshot ? 'multi_select')
         AND NOT EXISTS (SELECT FROM learning_answers a WHERE a.question_id=q.id)
         ORDER BY q.position"
    ).bind(run).bind(SKILL_CHOICE).fetch_all(&mut **tx).await.map_err(AppError::internal)?;
    if questions.is_empty() {
        return Ok(());
    }
    let ctx: LearningContext =
        serde_json::from_value(settings.clone()).map_err(AppError::internal)?;
    let lists: Vec<_> = questions.iter().map(|q| q.source_wordlist_id).collect();
    type Member = (Uuid, Uuid, Option<Json<WordlistMeaningSelection>>);
    let items: Vec<Member> = sqlx::query_as(
        "SELECT wordlist_id,entry_id,meaning_selection FROM wordlist_items
           WHERE wordlist_id=ANY($1) AND entry_id IS NOT NULL",
    )
    .bind(lists)
    .fetch_all(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    let members = items.iter().map(|(l, e, _)| (*l, *e)).collect();
    let selections: MeaningSelections = items
        .into_iter()
        .filter_map(|(l, e, s)| Some(((l, e), s?)))
        .collect();
    let mut catalogue = Pool::for_members(tx, members, &ctx, &selections).await?;
    let policy = if catalogue.private_skill() {
        structured::curated::Policy::load(tx).await?
    } else {
        Default::default()
    };
    let stale = || conflict("练习释义或候选来源已变化，请重新预览");
    for q in questions {
        let mut answer = q.answer_snapshot.0;
        let mut siblings = HashSet::new();
        let route = if let Some(choice) = &answer.choice {
            let target = &choice.content.target;
            if catalogue.skill_selection(&target.source).as_ref() != Some(target) {
                return Err(stale());
            }
            if choice
                .usage
                .as_ref()
                .is_some_and(|u| u.is_sentence == Some(true))
            {
                siblings.extend(
                    choice
                        .content
                        .options
                        .iter()
                        .map(|o| &o.candidate.source)
                        .filter(|s| {
                            s.entry_id == target.source.entry_id
                                && s.sense_id != target.source.sense_id
                        })
                        .map(|s| s.definition_id),
                );
            }
            ChoiceRoute {
                positive: vec![target.clone()],
                usage: choice.usage.clone(),
                translation: choice.usage_translation.clone(),
                id: choice.question_id,
                form: target.source.form_id,
                list_scoped: false,
            }
        } else {
            let multi = answer.multi_select.as_ref().ok_or_else(stale)?;
            let positive: Vec<_> = multi
                .options
                .iter()
                .filter(|o| o.correct)
                .map(|o| {
                    catalogue
                        .skill_selection(&o.source)
                        .filter(|r| r.definition == o.definition)
                        .ok_or_else(stale)
                })
                .collect::<Result<_, _>>()?;
            let target = positive.first().ok_or_else(stale)?;
            ChoiceRoute {
                usage: Some(LearningUsage {
                    text: multi.prompt.clone(),
                    highlight_start: multi.highlight_start,
                    highlight_end: multi.highlight_end,
                    is_sentence: None,
                }),
                form: target.source.form_id,
                id: multi.structure_id,
                translation: None,
                list_scoped: multi.list_scoped,
                positive,
            }
        };
        let target = &route.positive[0].source;
        let selected = selections.get(&(q.source_wordlist_id, target.entry_id));
        if (route.positive.len() > 1 && route.list_scoped != selected.is_some())
            || selected.is_some_and(|s| {
                s.publication_id != target.publication_id
                    || (route.list_scoped && s.definition_ids.len() != route.positive.len())
                    || route
                        .positive
                        .iter()
                        .any(|p| !s.definition_ids.contains(&p.source.definition_id))
            })
        {
            return Err(stale());
        }
        for _ in 0..4 {
            let wrong = catalogue
                .skill_draw(
                    tx,
                    q.source_wordlist_id,
                    &ctx,
                    &route.positive,
                    &siblings,
                    Uuid::now_v7(),
                )
                .await?
                .map_err(|_| stale())?;
            fill_options(&mut answer, route.clone(), wrong, &ctx);
            if answer
                .multi_select
                .as_ref()
                .is_some_and(|multi| !policy.allows(multi, true))
            {
                return Err(stale());
            }
            if material(&answer)?.is_none_or(|key| !q.material_history.contains(&key)) {
                break;
            }
        }
        sqlx::query("UPDATE learning_questions SET answer_snapshot=$2 WHERE id=$1")
            .bind(q.id)
            .bind(Json(answer))
            .execute(&mut **tx)
            .await
            .map_err(AppError::internal)?;
    }
    Ok(())
}

#[test]
fn skill_sentence_uses_the_annotated_form_for_identical_inflections() {
    use crate::lexicon::published::PublishedContentV3;
    use serde_json::json;

    let id = Uuid::now_v7();
    let past = Uuid::from_u128(1);
    let participle = Uuid::from_u128(2);
    let participle_variant = Uuid::now_v7();
    let form = |id: Uuid, kind: &str, spelling: &str| {
        json!({
            "id":id,"form_type":kind,"regional_variants":{"mode":"common","common":{
                "id":if id == participle {participle_variant} else {Uuid::now_v7()},"dialect":"common","spelling":spelling,"origin":"manual","pronunciations":[]
            }}
        })
    };
    let mut source = LearningSource {
        wordlist_id:id,publication_id:id,entry_id:id,membership_id:id,public_generation:None,
        revision:1,archive_generation:0,
        content:PublishedContentV3{
            excluded_form_ids:HashSet::new(),
            forms:serde_json::from_value(json!({"pos":[{
                "pos_id":id,"pos":"verb","forms":[form(id,"base","look after"),form(past,"past","looked after"),
                    form(participle,"past_participle","looked after")],
                "form_groups":[{"id":Uuid::now_v7(),"is_regular":true,"scope":"general",
                    "dialect_rules":{"spelling_mode":"unified","phonetic_mode":"unified"},
                    "members":[{"id":Uuid::now_v7(),"form_id":id},{"id":Uuid::now_v7(),"form_id":past},
                        {"id":Uuid::now_v7(),"form_id":participle}]}]
            }]})).unwrap(),
            meanings:serde_json::from_value(json!({"sense_groups":[],"pos":[{
                "pos_id":id,"grammar_structures":[],"senses":[{
                    "id":id,"sub_pos":"vt","level":"A1","depends_on_context":true,"sentences":[],
                    "definitions":[],"relations":[]
                }]
            }]})).unwrap(),
        },
    };
    let target = serde_json::from_value(json!({
        "candidate_ref":"phrase","content_fingerprint":"phrase","spelling":"look after",
        "part_of_speech":"verb","level":"A1","definition":"照顾","other_definitions":[],
        "accepted_spellings":["look after"],"answer_profile":"BrE","form_type":"base","teaching_eligible":true,
        "source":{"entry_id":id,"publication_id":id,"pos_id":id,"sense_id":id,"definition_id":id,"form_id":id}
    })).unwrap();
    let mut published: NextPublicationSnapshot=serde_json::from_value(json!({
        "draft":{"schema_version":1,"headword":"look after","forms":[],"senses":[{
            "id":id,"part_of_speech":"verb","definitions":[],"equivalents":[],"sentence_ids":[id]
        }]},"relation_targets":[],"sentence_resources":[{
            "id":id,"target_language":"en","owner_id":id,"revision":1,"updated_at":chrono::Utc::now(),"reference_count":1,
            "draft":{"schema_version":1,"variants":[{
                "id":id,"locale":"en","level":"A1","content":{"version":2,"text":"Léa has looked after my dog.","annotations":[]},
                "translations":[],
                "associations":[{"id":id,"source_dialect":"common","source_segments":[{"start":8,"end":20,"surface":"looked after"}],
                    "target":{"state":"linked","target_source":"lexicon_next","target_entry_id":id,
                    "target_pos_id":id,"target_form_id":participle,"target_base_form_id":id,"target_variant_id":participle_variant,"target_sense_id":id}}]
            }]}
        }]
    })).unwrap();
    let route = |source: &LearningSource, published: &NextPublicationSnapshot| {
        FrameEvidence {
            source,
            published: Some(published),
            rows: vec![],
            dialect: Dialect::Uk,
            level: "A1",
        }
        .sentence(&target)
    };
    let choice = route(&source, &published)
        .expect("explicit participle must win over the lower past-tense id");
    assert_eq!(choice.form, participle);
    let usage = choice.usage.unwrap();
    assert_eq!((usage.highlight_start, usage.highlight_end), (8, 20));
    source.content.excluded_form_ids.insert(participle);
    assert!(route(&source, &published).is_none());
    source.content.excluded_form_ids.clear();
    let link = &mut published.sentence_resources[0].draft.variants[0]
        .associations
        .as_mut()
        .unwrap()[0];
    link.source_segments[0].end = 14;
    link.source_segments[0].surface = "looked".into();
    assert!(route(&source, &published).is_none());
}
