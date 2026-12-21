//! Incrementally memoize public, deterministic strict draws, including failures.
//! Never store a wordlist, learner, progress or materialized answer here.
use super::ChoiceSnapshot;
use crate::question_bank::dto::{QuestionCandidate, QuestionSource};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

type Draw = Result<Arc<ChoiceSnapshot>, &'static str>;

#[derive(Default)]
pub(crate) struct Draws(Mutex<Entries>);

#[derive(Default)]
struct Entries {
    bytes: usize,
    items: HashMap<QuestionSource, (String, Draw)>,
}

impl Draws {
    pub(crate) fn remember(&self, draw: Arc<ChoiceSnapshot>) {
        self.insert(&draw.content.target, Ok(draw.clone()));
    }

    pub(crate) fn prepared(&self, target: &QuestionCandidate) -> Option<Arc<ChoiceSnapshot>> {
        self.get(target)?
            .ok()
            .filter(|draw| draw.content.target == *target)
    }

    pub(super) fn get(&self, target: &QuestionCandidate) -> Option<Draw> {
        let entries = self.0.lock().expect("public choice draws");
        let (fingerprint, draw) = entries.items.get(&target.source)?;
        (fingerprint == &target.content_fingerprint).then(|| draw.clone())
    }

    pub(super) fn insert(&self, target: &QuestionCandidate, draw: Draw) {
        const LIMIT: usize = 12 * 1024 * 1024;
        let bytes = match &draw {
            Err(_) => 0,
            Ok(choice) => {
                let Ok(data) = serde_json::to_vec(choice.as_ref()) else {
                    return;
                };
                data.len()
            }
        } + target.content_fingerprint.len()
            + std::mem::size_of::<QuestionSource>();
        if bytes > LIMIT {
            return;
        }
        let mut entries = self.0.lock().expect("public choice draws");
        if entries.items.contains_key(&target.source) {
            return;
        }
        if entries.bytes + bytes > LIMIT || entries.items.len() >= 8192 {
            *entries = Entries::default();
        }
        entries.bytes += bytes;
        entries.items.insert(
            target.source.clone(),
            (target.content_fingerprint.clone(), draw),
        );
    }
}
