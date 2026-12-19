//! Private options carry membership and saved content, never a synthetic publication.
use super::*;
use crate::{
    learning_tasks::{
        question::{AnswerSnapshot, Candidate, leaks},
        repository::{QuestionRow, SourceAccess},
    },
    question_bank::algorithm::definitions_overlap,
    wordlists::dto::CustomWord,
};
use rand::seq::SliceRandom;
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct OptionSnapshot {
    pub item_id: Uuid,
    membership: Uuid,
    pub word: CustomWord,
    pub option_id: String,
}

pub(crate) fn custom_choice(target: &Candidate, peers: &[Candidate]) -> Option<Candidate> {
    draw(target, peers, 0)
}
fn draw(target: &Candidate, peers: &[Candidate], offset: usize) -> Option<Candidate> {
    let mut selected = vec![target];
    for peer in peers[offset..].iter().chain(&peers[..offset]) {
        if peer.source_wordlist_id != target.source_wordlist_id
            || selected.iter().any(|s| {
                s.answer.keys == peer.answer.keys
                    || definitions_overlap(&s.prompt.definition, &peer.prompt.definition)
                    || leaks(&peer.prompt.definition, &s.answer.keys[0])
                    || leaks(&s.prompt.definition, &peer.answer.keys[0])
            })
        {
            continue;
        }
        // A second entry for the same surface can make a seemingly unrelated option correct.
        if peers.iter().any(|s| {
            s.source_wordlist_id == target.source_wordlist_id
                && s.answer.keys == target.answer.keys
                && definitions_overlap(&s.prompt.definition, &peer.prompt.definition)
        }) {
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
                item_id: p.custom_item_id?,
                membership: p.source_membership_id,
                word: p.answer.custom_word.clone()?,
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
            .any(|o| Some(o.item_id) == q.custom_item_id)
        && a.custom_options.iter().all(|o| {
            access.custom.iter().any(|s| {
                s.wordlist_id == q.source_wordlist_id
                    && s.item_id == o.item_id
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
    if history.is_empty() {
        return Ok(());
    }
    let Some(target) = peers.iter().find(|p| p.source_membership_id == membership) else {
        return Ok(());
    };
    let local: Vec<_> = peers
        .iter()
        .filter(|p| p.source_wordlist_id == target.source_wordlist_id)
        .cloned()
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
    Ok(grade_item(a, Some(target.item_id), id)?.1)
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
    Ok((id.into(), Some(item.item_id) == target))
}
