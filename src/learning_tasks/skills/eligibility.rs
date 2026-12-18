//! Student-facing scope is independent of the inventory used to reject
//! ambiguous answers. Never trim the latter to the selected meanings.
use super::frequency::frequency;
use crate::{
    learning_tasks::{
        dto::LearningContext,
        question::{LearningSource, structured::within_level},
    },
    lexicon::{
        dto::{Dialect, WordDefinitionV3},
        published::allowed_form_senses,
    },
};
use std::collections::{BTreeMap, HashMap, HashSet};
use uuid::Uuid;

type Sense = (Uuid, Uuid, Uuid);
#[derive(Default)]
pub(super) struct Inventory {
    pub eligible: HashMap<Sense, u32>,
    pub reasons: BTreeMap<String, i64>,
    forms: HashSet<(Uuid, Uuid, Uuid)>,
    structures: HashMap<(Uuid, Uuid, Uuid), HashSet<Uuid>>,
}
pub(super) fn inventory(
    sources: &[LearningSource],
    ctx: &LearningContext,
    corpus: &HashMap<Uuid, u32>,
) -> Inventory {
    let mut result = Inventory::default();
    let mut visited = HashSet::new();
    let dialect = if ctx.english_variant == "BrE" {
        Dialect::Uk
    } else {
        Dialect::Us
    };
    for source in sources {
        let entry = source.entry_id;
        if !visited.insert(entry) {
            continue;
        }
        for pos in &source.content.forms.pos {
            let Some(meanings) = source
                .content
                .meanings
                .pos
                .iter()
                .find(|m| m.pos_id == pos.pos_id)
            else {
                continue;
            };
            let mut base = HashSet::new();
            for form in &pos.forms {
                if source.content.excluded_form_ids.contains(&form.id)
                    || !form
                        .regional_variants
                        .variants()
                        .iter()
                        .any(|v| v.dialect == dialect || v.dialect == Dialect::Common)
                {
                    continue;
                }
                for s in allowed_form_senses(pos, &source.content.meanings, form.id) {
                    if within_level(&s.level, &ctx.cefr_level) {
                        result.forms.insert((entry, pos.pos_id, form.id));
                        if form.form_type.as_str() == "base" {
                            base.insert(s.id);
                        }
                    }
                }
            }
            let frames: HashSet<_> = meanings
                .grammar_structures
                .iter()
                .filter(|g| {
                    g.variants
                        .iter()
                        .any(|v| v.dialect == dialect || v.dialect == Dialect::Common)
                })
                .map(|g| g.id)
                .collect();
            for sense in &meanings.senses {
                let mut clue = false;
                for definition in &sense.definitions {
                    if let WordDefinitionV3::ZhDefinition {
                        level,
                        grammar_structure_id,
                        content,
                        ..
                    } = definition
                    {
                        if let Some(id) = grammar_structure_id.filter(|id| frames.contains(id)) {
                            result
                                .structures
                                .entry((entry, pos.pos_id, id))
                                .or_default()
                                .insert(sense.id);
                        }
                        clue |= within_level(level, &ctx.cefr_level)
                            && !content.text().trim().is_empty();
                    }
                }
                let reason = if !within_level(&sense.level, &ctx.cefr_level) {
                    Some("level")
                } else if sense.depends_on_context {
                    Some("needs_context")
                } else if !base.contains(&sense.id) {
                    Some("no_base_form")
                } else if !clue {
                    Some("missing_definition")
                } else {
                    None
                };
                if let Some(r) = reason {
                    *result.reasons.entry(r.to_owned()).or_default() += 1;
                    continue;
                }
                let rank = frequency(corpus.get(&entry).copied(), sense.frequency.as_deref())
                    .and_then(|n| u32::try_from(n).ok())
                    .unwrap_or(0);
                result.eligible.insert((entry, pos.pos_id, sense.id), rank);
            }
        }
    }
    tracing::debug!(
        event = "skill_inventory",
        forms = result.forms.len(),
        senses = result.eligible.len(),
        structures = result.structures.len()
    );
    result
}
