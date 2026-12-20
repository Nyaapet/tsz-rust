//! Private options carry membership and saved content, never a synthetic publication.
use super::*;
use crate::{
    learning_tasks::{
        dto::LearningContext,
        question::{
            self, AnswerSnapshot, Candidate, LearningSource, leaks, structured::MeaningSelections,
        },
        repository::{QuestionRow, SourceAccess},
    },
    question_bank::algorithm::definitions_overlap,
    wordlists::dto::CustomWord,
};
use rand::{SeedableRng, rngs::StdRng, seq::SliceRandom};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct OptionSnapshot {
    pub item_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    platform: Option<PlatformSource>,
    membership: Uuid,
    pub word: CustomWord,
    pub option_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PlatformSource {
    entry: Uuid,
    publication: Uuid,
    archive_generation: i64,
}

// Keep the platform pool one-way. Scope each publication separately because
// the same entry can have different selected meanings in two lists.
pub(crate) fn choice_peers(
    custom: &[Candidate],
    sources: &[LearningSource],
    context: &LearningContext,
    selections: &MeaningSelections,
) -> Result<Vec<Candidate>, AppError> {
    let lists: std::collections::HashSet<_> = custom.iter().map(|c| c.source_wordlist_id).collect();
    let mut peers = custom.to_vec();
    for source in sources.iter().filter(|s| lists.contains(&s.wordlist_id)) {
        peers.extend(question::class_reading_candidates(
            std::slice::from_ref(source),
            context,
            selections,
        )?);
    }
    Ok(peers)
}

pub(crate) fn custom_choice(target: &Candidate, peers: &[Candidate]) -> Option<Candidate> {
    // The preview hashes the answer snapshot. Use a reproducible sample per
    // item and list revision, then shuffle the displayed options at run time.
    let mut local: Vec<_> = peers
        .iter()
        .filter(|p| p.source_wordlist_id == target.source_wordlist_id)
        .collect();
    let mut seed = [0; 32];
    seed[..16].copy_from_slice(target.source_membership_id.as_bytes());
    seed[16..24].copy_from_slice(&target.source_revision.to_le_bytes());
    local.shuffle(&mut StdRng::from_seed(seed));
    // Freeze enough distinct sets for recognition without copying the entire
    // list into each question. A different option order alone is not evidence.
    let mut picked = None;
    let mut variants = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for offset in 0..local.len().min(32) {
        let Some(candidate) = draw(target, &local, offset) else {
            continue;
        };
        let mut definitions: Vec<_> = candidate
            .answer
            .custom_options
            .iter()
            .map(|o| o.word.definition.clone())
            .collect();
        definitions.sort();
        if !seen.insert(definitions) {
            continue;
        }
        if picked.is_none() {
            picked = Some(candidate);
        } else {
            variants.push(candidate.answer.custom_options);
        }
        if seen.len() == 3 || local.len() == 4 {
            break;
        }
    }
    let mut picked = picked?;
    picked.answer.custom_variants = Some(variants);
    Some(picked)
}

fn same_word(a: &Candidate, b: &Candidate) -> bool {
    a.source_membership_id == b.source_membership_id
        || a.answer.keys.iter().any(|k| b.answer.keys.contains(k))
}

fn draw(target: &Candidate, peers: &[&Candidate], offset: usize) -> Option<Candidate> {
    let aliases: Vec<_> = peers
        .iter()
        .filter(|s| same_word(s, target) && s.source_membership_id != target.source_membership_id)
        .collect();
    let mut selected = vec![target];
    for &peer in peers[offset..].iter().chain(&peers[..offset]) {
        if selected.iter().any(|s| {
            same_word(s, peer)
                || definitions_overlap(&s.prompt.definition, &peer.prompt.definition)
                || s.answer
                    .keys
                    .iter()
                    .any(|key| leaks(&peer.prompt.definition, key))
                || peer
                    .answer
                    .keys
                    .iter()
                    .any(|key| leaks(&s.prompt.definition, key))
        }) {
            continue;
        }
        // A second entry for the same surface can make a seemingly unrelated option correct.
        if aliases
            .iter()
            .any(|s| definitions_overlap(&s.prompt.definition, &peer.prompt.definition))
        {
            continue;
        }
        selected.push(peer);
        if selected.len() == 4 {
            break;
        }
    }
    if selected.len() != 4 {
        return None;
    }
    let mut c = target.clone();
    c.answer.custom_options = selected
        .into_iter()
        .map(|p| {
            Some(OptionSnapshot {
                item_id: p.custom_item_id,
                platform: if let Some(entry) = p.entry_id {
                    Some(PlatformSource {
                        entry,
                        publication: p.publication_id?,
                        archive_generation: p.entry_archive_generation?,
                    })
                } else {
                    None
                },
                membership: p.source_membership_id,
                word: match &p.answer.custom_word {
                    Some(word) => word.clone(),
                    None => CustomWord {
                        word: p.answer.answers.first()?.clone(),
                        definition: p.prompt.definition.clone(),
                    },
                },
                option_id: String::new(),
            })
        })
        .collect::<Option<_>>()?;
    Some(c)
}
pub(crate) fn available(a: &AnswerSnapshot, access: &SourceAccess, q: &QuestionRow) -> bool {
    a.custom_options.len() == 4
        && a.custom_options
            .iter()
            .any(|o| o.item_id == q.custom_item_id)
        && a.custom_options
            .iter()
            .chain(a.custom_variants.iter().flatten().flatten())
            .all(|o| {
                if let Some(p) = &o.platform {
                    return o.item_id.is_none()
                        && access.members.get(&(q.source_wordlist_id, p.entry))
                            == Some(&o.membership)
                        && access.publication_identity(&p.entry)
                            == Some((p.publication, p.archive_generation, true));
                }
                access.custom.iter().any(|s| {
                    s.wordlist_id == q.source_wordlist_id
                        && Some(s.item_id) == o.item_id
                        && s.learning_membership_id == o.membership
                        && s.custom_word.word == o.word.word
                        && s.custom_word.definition == o.word.definition
                })
            })
}
pub(super) fn material(a: &AnswerSnapshot) -> Result<Vec<u8>, AppError> {
    let mut options: Vec<_> = a
        .custom_options
        .iter()
        .map(|o| &o.word.definition)
        .collect();
    options.sort();
    crate::platform::hash_json(&(&a.answers, options))
}

// Only the authorized, frozen members of this cycle can supply alternate material.
pub(super) fn rotate(
    a: &mut AnswerSnapshot,
    peers: &[Candidate],
    membership: Uuid,
    history: &[Vec<u8>],
) -> Result<(), AppError> {
    if let Some(mut sets) = a.custom_variants.take() {
        if sets.is_empty() {
            return Ok(());
        }
        sets.push(std::mem::take(&mut a.custom_options));
        sets.shuffle(&mut rand::rng());
        for options in sets {
            a.custom_options = options;
            if !history.contains(&material(a)?) {
                break;
            }
        }
        return Ok(());
    }
    if history.is_empty() {
        return Ok(());
    }
    let Some(target) = peers.iter().find(|p| p.source_membership_id == membership) else {
        return Ok(());
    };
    let local: Vec<_> = peers
        .iter()
        .filter(|p| p.source_wordlist_id == target.source_wordlist_id)
        .collect();
    for offset in 0..local.len().min(32) {
        if let Some(candidate) = draw(target, &local, offset)
            && !history.contains(&material(&candidate.answer)?)
        {
            a.custom_options = candidate.answer.custom_options;
            break;
        }
    }
    Ok(())
}

pub(crate) fn shuffle(a: &mut AnswerSnapshot) {
    a.custom_variants = None;
    a.custom_options.shuffle(&mut rand::rng());
    for o in &mut a.custom_options {
        o.option_id = Uuid::now_v7().to_string();
    }
    if let Some(m) = a.multi_select.as_mut() {
        m.shuffle();
    }
    crate::question_bank::learning::shuffle_answer(a, None);
}
pub(crate) fn grade(
    a: &AnswerSnapshot,
    q: &QuestionRow,
    id: &str,
) -> Result<(String, bool), AppError> {
    grade_item(a, q.custom_item_id, id)
}

/// A class goal retains the membership that was frozen alongside the options.
pub(crate) fn grade_class(
    a: &AnswerSnapshot,
    membership: Uuid,
    id: &str,
) -> Result<bool, AppError> {
    let target = a
        .custom_options
        .iter()
        .find(|o| o.membership == membership)
        .ok_or_else(|| invalid("本题选项不可用"))?;
    Ok(grade_item(a, target.item_id, id)?.1)
}

fn grade_item(
    a: &AnswerSnapshot,
    target: Option<Uuid>,
    id: &str,
) -> Result<(String, bool), AppError> {
    let item = a
        .custom_options
        .iter()
        .find(|o| !id.is_empty() && o.option_id == id)
        .ok_or_else(|| invalid("请选择本题的选项"))?;
    Ok((id.into(), target.is_some() && item.item_id == target))
}
