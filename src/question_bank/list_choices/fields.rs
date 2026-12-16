//! Lexical cues for comparing visible options. Nothing in this module
//! grants eligibility, supplies a translation or asserts synonymy.
use super::Row;
use std::{collections::HashMap, sync::LazyLock};

#[derive(Clone, Copy, Default)]
pub(super) struct Fields {
    left: u128,
    right: u128,
}

#[derive(Default)]
struct Index {
    labels: HashMap<&'static str, Fields>,
    phrases: HashMap<&'static str, Fields>,
    count: u32,
    words: HashMap<&'static str, u128>,
    definitions: HashMap<&'static str, u128>,
    descriptions: HashMap<&'static str, u128>,
    topics: u32,
}

static INDEX: LazyLock<HashMap<&'static str, Index>> = LazyLock::new(|| {
    let mut by_pos = HashMap::<_, Index>::new();
    for line in include_str!("fields.tsv")
        .lines()
        .filter(|s| !s.starts_with('#') && !s.is_empty())
    {
        let mut parts = line.split('\t');
        let pos = parts.next().expect("part of speech");
        let _dimension = parts.next().expect("semantic field");
        let labels = parts.next().expect("field members");
        let index = by_pos.entry(pos).or_default();
        let bit = 1u128
            .checked_shl(index.count)
            .expect("too many fields for one POS");
        index.count += 1;
        let (left, right) = labels.split_once(" | ").unwrap_or((labels, labels));
        for (text, is_left) in [(left, true), (right, false)] {
            for item in text.split_whitespace() {
                let field = if let Some(phrase) = item.strip_prefix('*') {
                    index.phrases.entry(phrase).or_default()
                } else {
                    index.labels.entry(item).or_default()
                };
                if is_left {
                    field.left |= bit
                } else {
                    field.right |= bit
                }
            }
        }
    }
    for line in include_str!("topics.tsv").lines() {
        let mut parts = line.split('\t');
        let pos = parts.next().expect("part of speech");
        let _name = parts.next().expect("topic");
        let words = parts.next().expect("English terms");
        let definitions = parts.next().expect("Chinese terms");
        let index = by_pos.entry(pos).or_default();
        let bit = 1u128
            .checked_shl(index.topics)
            .expect("too many topics for one POS");
        index.topics += 1;
        for word in words.split_whitespace() {
            *index.words.entry(word).or_default() |= bit;
        }
        for text in definitions.split_whitespace() {
            let mask = if let Some(phrase) = text.strip_prefix('*') {
                index.descriptions.entry(phrase).or_default()
            } else {
                index.definitions.entry(text).or_default()
            };
            *mask |= bit;
        }
    }
    by_pos
});

#[derive(Default, Clone, Copy)]
pub(super) struct Topics {
    word: u128,
    definition: u128,
}

impl Topics {
    pub(super) fn for_row(row: &Row) -> Self {
        let Some(index) = INDEX.get(row.part_of_speech.as_str()) else {
            return Self::default();
        };
        let word = index
            .words
            .get(row.spelling.to_ascii_lowercase().as_str())
            .copied()
            .unwrap_or_default();
        let mut definition = 0;
        for label in row.definition.split(['；', ';', '、', '/', '／']) {
            if let Some(mask) = index.definitions.get(label.trim()) {
                definition |= mask;
            }
        }
        for (phrase, mask) in &index.descriptions {
            if row.definition.contains(phrase) {
                definition |= mask;
            }
        }
        Self { word, definition }
    }

    pub(super) fn matches(self, label: Self) -> bool {
        self.word & label.definition != 0
    }
}

impl Fields {
    pub(super) fn for_label(row: &Row) -> Self {
        Self::for_text(&row.part_of_speech, &row.definition)
    }

    pub(super) fn for_text(pos: &str, definition: &str) -> Self {
        let mut found = Self::default();
        let Some(index) = INDEX.get(pos) else {
            return found;
        };
        for text in definition.split(['；', ';', '、', '/', '／']) {
            if let Some(&field) = index.labels.get(text.trim()) {
                found.include(field);
            }
        }
        for (&phrase, &field) in &index.phrases {
            if definition.contains(phrase) {
                found.include(field);
            }
        }
        found
    }

    pub(super) fn include(&mut self, other: Self) {
        self.left |= other.left;
        self.right |= other.right;
    }

    pub(super) fn is_empty(self) -> bool {
        self.left | self.right == 0
    }

    fn shared(self, other: Self) -> u128 {
        (self.left & other.right) | (self.right & other.left)
    }

    pub(super) fn contrast(self, spelling: Self, option: Self) -> u8 {
        let direct = self.shared(option);
        let additional = spelling.shared(option) & !direct;
        (3 * direct.count_ones() + 2 * additional.count_ones()).min(32) as u8
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn field_cues_preserve_role_and_whole_alternative_boundaries() {
        let fields = |label| Fields::for_text("noun", label);
        let body = fields("手掌");
        assert_ne!(body.shared(fields("手腕")), 0);
        assert_eq!(body.shared(fields("二手书")), 0);
        assert_eq!(fields("红色").shared(fields("非蓝色")), 0);
        assert!(Fields::for_text("verb", "星期日").is_empty());
        assert_ne!(fields("星期一").shared(fields("周四")), 0);
    }

    #[test]
    fn visible_direction_and_word_class_control_topic_matches() {
        let mut group_sizes = HashMap::new();
        let mut topics = std::collections::HashSet::new();
        for line in include_str!("topics.tsv").lines() {
            let parts = line.split('\t').collect::<Vec<_>>();
            assert_eq!(parts.len(), 4);
            assert!(topics.insert((parts[0], parts[1])));
            assert!(parts[2].split_whitespace().count() >= 4);
            assert!(parts[3].split_whitespace().count() >= 4);
            let count = group_sizes.entry(parts[0]).or_insert(0);
            *count += 1;
            assert!(*count <= u128::BITS);
        }
        let topics = |word: &str, definition: &str| {
            let mut row = super::super::tests::rows(&[definition]).remove(0);
            row.spelling = word.to_owned();
            Topics::for_row(&row)
        };
        let instrument = topics("Violin", "小提琴");
        let fruit = topics("pear", "梨子");
        let label = topics("organ", "风琴");
        assert!(instrument.matches(label));
        assert!(!fruit.matches(label));
        assert!(!instrument.matches(topics("organ", "器官")));
    }

    #[test]
    fn field_index_has_unique_names_and_nonempty_members() {
        let mut names = std::collections::HashSet::new();
        for line in include_str!("fields.tsv")
            .lines()
            .filter(|l| !l.starts_with('#'))
        {
            let parts = line.split('\t').collect::<Vec<_>>();
            assert_eq!(parts.len(), 3);
            assert!(names.insert((parts[0], parts[1])));
            assert!(!parts[1].is_empty());
            assert!(parts[2].split(" | ").count() <= 2);
            assert!(
                parts[2]
                    .split(" | ")
                    .all(|s| s.split_whitespace().count() >= 2)
            );
            assert!(
                parts[2]
                    .split_whitespace()
                    .filter_map(|w| w.strip_prefix('*'))
                    .all(|s| s.chars().count() >= 3)
            );
        }
    }
}
