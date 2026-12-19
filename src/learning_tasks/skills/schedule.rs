use std::{
    cmp::Reverse,
    collections::{HashMap, HashSet},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum Kind {
    Choice,
    Multi,
    Spelling,
    Dictation,
    Translation,
}
impl Kind {
    pub fn wire(self) -> super::SkillKind {
        use super::SkillKind::*;
        match self {
            Self::Choice => SingleChoice,
            Self::Spelling => Spelling,
            Self::Dictation => Dictation,
            Self::Multi => MultiSelect,
            Self::Translation => Translation,
        }
    }
    pub fn parse(s: &str) -> Self {
        match s {
            "spelling" => Self::Spelling,
            "dictation" => Self::Dictation,
            "multi_select" => Self::Multi,
            "translation" => Self::Translation,
            _ => Self::Choice,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Choice => "single_choice",
            Self::Multi => "multi_select",
            Self::Translation => "translation",
            Self::Spelling => "spelling",
            Self::Dictation => "dictation",
        }
    }
}
#[derive(Debug)]
pub(crate) struct Item {
    pub word: String,
    pub goal: String,
    pub recognition: Vec<String>,
    pub kind: Kind,
    pub position: usize,
    // Relative to the server's business day. Positive values are not due yet.
    pub due: Option<i32>,
    pub failed: bool,
    pub frequency: u32,
    pub wait: i64,
    pub seen: bool,
}
impl Item {
    pub fn keys(&self) -> &[String] {
        if self.recognition.is_empty() {
            std::slice::from_ref(&self.goal)
        } else {
            &self.recognition
        }
    }
}
fn allocate(n: usize, due: usize, fresh: usize, due_first: bool) -> (usize, usize) {
    let quota = if n == 1 {
        usize::from(due_first)
    } else {
        (n * 6 + 5) / 10
    };
    let review = quota.max(n.saturating_sub(fresh)).min(due);
    (review, fresh.min(n - review))
}
pub(crate) fn group_sizes(selected: &[usize], items: &[Item]) -> Vec<usize> {
    let mut groups = Vec::new();
    let mut last = None;
    for &id in selected {
        let kind = items[id].kind;
        if last != Some(kind) || groups.last() == Some(&10) {
            groups.push(0);
        }
        *groups.last_mut().unwrap() += 1;
        last = Some(kind);
    }
    groups
}
pub(crate) fn select_batch(
    items: &[Item],
    limit: usize,
    due_first: bool,
    translation_only: bool,
) -> Vec<usize> {
    let mut due = Vec::new();
    let mut fresh = Vec::new();
    for (i, x) in items.iter().enumerate() {
        match x.due {
            None => fresh.push(i),
            Some(d) if d <= 0 => due.push(i),
            _ => {}
        }
    }
    let n = limit.min(20);
    let (reviews, _) = allocate(n, due.len(), fresh.len(), due_first);
    due.sort_by_key(|&i| {
        let x = &items[i];
        (x.due, !x.failed, Reverse(x.frequency), x.position)
    });
    fresh.sort_by_key(|&i| {
        let x = &items[i];
        (x.seen, Reverse(x.frequency), x.position)
    });
    let mut words = HashMap::<&str, usize>::new();
    let mut goals = HashSet::new();
    let mut selected = Vec::new();
    let mut kinds = HashMap::<Kind, usize>::new();
    // Reserve the oldest waiting goal, then one slot for each scarce kind.
    let mut priority = Vec::new();
    if let Some(&i) = fresh.iter().min_by_key(|&&i| Reverse(items[i].wait))
        && items[i].wait > 0
    {
        priority.push(i);
    }
    let mut types = [
        Kind::Choice,
        Kind::Multi,
        Kind::Spelling,
        Kind::Dictation,
        Kind::Translation,
    ];
    types.sort_by_key(|k| fresh.iter().filter(|&&i| items[i].kind == *k).count());
    for k in types {
        if let Some(&i) = fresh.iter().find(|&&i| {
            items[i].kind == k && !priority.iter().any(|&j| items[j].goal == items[i].goal)
        }) {
            priority.push(i);
        }
    }
    let max = if translation_only
        && items
            .iter()
            .all(|x| x.kind == Kind::Translation && x.word == items[0].word)
    {
        3
    } else {
        2
    };
    for cap in 1..=max {
        for (lane, quota, review) in [(&due, reviews, true), (&fresh, n, false), (&due, n, true)] {
            while selected.len() < quota {
                let Some(i) = lane
                    .iter()
                    .copied()
                    .filter(|&i| {
                        let x = &items[i];
                        x.keys().iter().all(|k| !goals.contains(k))
                            && words.get(x.word.as_str()).copied().unwrap_or(0) < cap
                    })
                    .min_by_key(|&i| {
                        let x = &items[i];
                        if review {
                            return (0, 0);
                        }
                        (
                            priority.iter().position(|&j| i == j).unwrap_or(usize::MAX),
                            kinds.get(&x.kind).copied().unwrap_or(0),
                        )
                    })
                else {
                    break;
                };
                let x = &items[i];
                goals.extend(x.keys());
                *words.entry(&x.word).or_default() += 1;
                *kinds.entry(x.kind).or_default() += 1;
                selected.push(i);
            }
        }
    }
    // The review block tests recall before recognition. New learning does the reverse.
    let mut ordered = Vec::new();
    for (review, sequence) in [
        (
            true,
            [
                Kind::Spelling,
                Kind::Dictation,
                Kind::Translation,
                Kind::Multi,
                Kind::Choice,
            ],
        ),
        (
            false,
            [
                Kind::Choice,
                Kind::Multi,
                Kind::Spelling,
                Kind::Dictation,
                Kind::Translation,
            ],
        ),
    ] {
        loop {
            let before = ordered.len();
            for kind in sequence {
                for _ in 0..10 {
                    let matches =
                        |&i: &usize| items[i].kind == kind && items[i].due.is_some() == review;
                    let slot = selected
                        .iter()
                        .position(|&i| {
                            matches(&i)
                                && !ordered
                                    .iter()
                                    .rev()
                                    .take(3)
                                    .any(|&j: &usize| items[j].word == items[i].word)
                        })
                        .or_else(|| selected.iter().position(matches));
                    let Some(slot) = slot else { break };
                    let id = selected.remove(slot);
                    ordered.push(id);
                }
            }
            if ordered.len() == before {
                break;
            }
        }
    }
    ordered
}

#[cfg(test)]
mod tests {
    use super::*;
    fn pool(n: usize) -> Vec<Item> {
        (0..n)
            .map(|i| Item {
                word: i.to_string(),
                goal: i.to_string(),
                recognition: vec![],
                kind: Kind::Choice,
                position: i,
                due: None,
                failed: false,
                frequency: 0,
                wait: 0,
                seen: false,
            })
            .collect()
    }
    #[test]
    fn dictation_schedules_due_before_fresh_without_future_items() {
        let mut items = pool(4);
        for x in &mut items {
            x.kind = Kind::Dictation;
        }
        items[2].due = Some(0);
        items[3].due = Some(1);
        let selected = select_batch(&items, 20, true, false);
        assert_eq!(selected, vec![2, 0, 1]);
        assert_eq!(group_sizes(&selected, &items), vec![3]);
    }
    #[test]
    fn split_and_refill() {
        assert_eq!(allocate(20, 6, 40, true), (6, 14));
        assert_eq!(allocate(20, 20, 20, true), (12, 8));
        assert_eq!(allocate(20, 0, 16, true), (0, 16));
        assert_eq!(allocate(1, 2, 2, false), (0, 1));
        assert_eq!(allocate(1, 2, 2, true), (1, 0));
    }
    #[test]
    fn group_boundaries_and_no_leak() {
        for n in [0, 1, 9, 10, 11, 20, 24] {
            let items = pool(n);
            let slots = select_batch(&items, 20, true, false);
            assert_eq!(slots.len(), n.min(20));
            assert_eq!(
                group_sizes(&slots, &items),
                if n == 0 {
                    vec![]
                } else if n <= 10 {
                    vec![n]
                } else {
                    vec![10, n.min(20) - 10]
                }
            );
        }
    }
    #[test]
    fn rare_kind_is_not_starved() {
        let mut items = pool(30);
        items[29].kind = Kind::Spelling;
        items[28].wait = 10;
        items[25].frequency = 20;
        items[21].due = Some(-1);
        let selected = select_batch(&items, 10, true, false);
        assert_eq!(selected[0], 21);
        assert!(selected.contains(&29) && selected.contains(&28) && selected.contains(&25));
        assert_eq!(selected, select_batch(&items, 10, true, false));
    }
    #[test]
    fn duplicate_word_cap() {
        let mut items = pool(4);
        for x in &mut items {
            x.word = "center".into();
        }
        assert_eq!(select_batch(&items, 20, true, false).len(), 2);
        items[1].goal = items[0].goal.clone();
        items[1].kind = Kind::Spelling;
        items.truncate(2);
        assert_eq!(select_batch(&items, 20, true, false).len(), 1);
    }
}
#[test]
fn skill_four_distinct_sentences_cap_at_three() {
    let items: Vec<Item> = (0..4)
        .map(|i| Item {
            word: "center".into(),
            goal: i.to_string(),
            recognition: vec![],
            kind: Kind::Translation,
            position: i,
            due: None,
            failed: false,
            frequency: 0,
            wait: 0,
            seen: false,
        })
        .collect();
    assert_eq!(select_batch(&items, 20, true, true).len(), 3);
    // A mixed batch with no other remaining material still obeys the two-slot cap.
    assert_eq!(select_batch(&items, 20, true, false).len(), 2);
}
