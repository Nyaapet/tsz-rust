//! Contextual, sense-bound option sets for closed word classes.
//! Selector text is never used as an answer without an exact published match.
use super::{material::Term, suggestions::Profile, *};
use std::{collections::BTreeMap, sync::LazyLock};
struct Slot {
    pos: &'static str,
    topic: &'static str,
    frame: &'static str,
    entries: BTreeMap<&'static str, &'static str>,
}
static SLOTS: LazyLock<Vec<Slot>> = LazyLock::new(|| {
    include_str!("../../ops/choice_quality/function_frames.tsv")
        .lines()
        .filter(|l| !l.starts_with('#') && !l.is_empty())
        .map(|line| {
            let mut fields = line.split('\t');
            Slot {
                pos: fields.next().unwrap(),
                topic: fields.next().unwrap(),
                frame: fields.next().unwrap(),
                entries: fields
                    .next()
                    .unwrap()
                    .split_whitespace()
                    .map(|v| v.split_once('=').unwrap())
                    .collect(),
            }
        })
        .collect()
});

fn matches(slot: &Slot, word: &str, label: &str) -> bool {
    slot.entries
        .get(word.to_lowercase().as_str())
        .is_some_and(|expected| *expected == label)
}
fn attested(t: &Term, slot: &Slot) -> Option<String> {
    if t.pos != slot.pos || t.definitions.is_empty() || t.british_word.is_empty() {
        return None;
    }
    // The same spelling and gloss may refer to time, position or source.
    // Avoid mixing those senses in a contextual pool indexed by one short label.
    if t.pos == "preposition" {
        let has = |needle: &str| t.definitions.iter().any(|d| d.contains(needle));
        let spatial = slot.topic == "空间介词";
        let allowed = match t.word.to_ascii_lowercase().as_str() {
            "from" => spatial && (has("起点") || has("出发")),
            "between" => spatial && (has("位置") || has("距离")),
            "among" => spatial && (has("中间") || has("围绕")),
            "to" => spatial && (has("目的地") || has("到达")),
            _ => true,
        };
        if !allowed {
            return None;
        }
    }
    let label = slot.entries.get(t.word.to_lowercase().as_str())?;
    if !matches(slot, &t.british_word, label) {
        return None;
    }
    t.equivalents
        .iter()
        .map(String::as_str)
        .chain(
            t.definitions
                .iter()
                .flat_map(|s| s.split(['；', '，', '。', ';', '、'])),
        )
        .map(str::trim)
        .find(|text| text == label && material::short(text))
        .map(str::to_owned)
}

pub(super) async fn catalog(
    conn: &mut sqlx::PgConnection,
) -> Result<BTreeMap<Uuid, Profile>, AppError> {
    let rows:Vec<DbJson<Term>>=sqlx::query_scalar("SELECT material FROM recognition.current_sources WHERE unchanged AND pos IN ('pronoun','preposition','conjunction','determiner','interjection')")
     .fetch_all(conn).await.map_err(AppError::internal)?;
    let mut result = BTreeMap::new();
    for DbJson(t) in &rows {
        for slot in SLOTS.iter() {
            if let Some(label) = attested(t, slot) {
                let neighbors: Vec<String> = slot
                    .entries
                    .keys()
                    .filter(|v| **v != t.word)
                    .map(|v| v.to_string())
                    .collect();
                let p = result.entry(t.id).or_insert_with(|| Profile {
                    anchor: None,
                    short_definition: label.clone(),
                    topic: slot.topic.to_owned(),
                    neighbors: vec![],
                    avoid: vec![],
                    independent: false,
                    requires_human_review: true,
                    role_only: true,
                });
                if p.short_definition == label {
                    for word in neighbors {
                        if p.neighbors.len() < 24 && !p.neighbors.contains(&word) {
                            p.neighbors.push(word);
                        }
                    }
                }
            }
        }
    }
    Ok(result)
}

/// A contextual reference remains private to this batch and cannot displace a
/// confirmed independent gloss. A later release still invalidates all four IDs.
pub(super) async fn extend(tx: &mut Tx<'_>, batch: Uuid) -> Result<(), AppError> {
    let active:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM recognition.items WHERE batch_id=$1 AND (profile->>'role_only'='true' OR profile->'anchor' IS NOT NULL))")
       .bind(batch).fetch_one(&mut **tx).await.map_err(AppError::internal)?;
    if !active {
        return Ok(());
    }
    for (id, p) in catalog(tx).await? {
        sqlx::query("INSERT INTO recognition.pool(batch_id,source_id,definition,topic,suggested)
        SELECT $1,s.id,$3,$4,true FROM recognition.current_sources s
        WHERE s.id=$2 AND s.unchanged AND NOT EXISTS(
          SELECT FROM recognition.items a WHERE a.source_id=s.id AND a.status='approved' AND a.draft->>'standalone_gloss'='true')
        AND EXISTS(SELECT FROM recognition.items i JOIN recognition.sources t ON t.id=i.source_id
         WHERE i.batch_id=$1 AND s.pos=t.pos AND s.level=ANY(public.cefr_levels_through(t.level)))
        ON CONFLICT (batch_id,source_id) DO UPDATE SET definition=EXCLUDED.definition,
             topic=EXCLUDED.topic,suggested=true")
       .bind(batch).bind(id).bind(&p.short_definition).bind(&p.topic).execute(&mut **tx).await.map_err(AppError::internal)?;
    }
    Ok(())
}

pub(super) fn frames(pos: &str, terms: &[RecognitionPeer]) -> Vec<(String, Vec<usize>)> {
    SLOTS
        .iter()
        .filter(|s| s.pos == pos)
        .filter_map(|s| {
            let members = terms
                .iter()
                .enumerate()
                .filter(|(_, p)| {
                    matches(s, &p.word, &p.definition) && matches(s, &p.british_word, &p.definition)
                })
                .map(|(n, _)| n + 1)
                .collect::<Vec<_>>();
            (members.len() >= 4).then(|| (s.frame.replace("{word}", "____"), members))
        })
        .collect()
}
pub(super) fn patterns(term: &Term, peers: &[Term]) -> Vec<Value> {
    let terms: Vec<_> = std::iter::once(term.peer())
        .chain(peers.iter().map(Term::peer))
        .collect();
    let mut plans = Vec::new();
    let mut repeats = Vec::new();
    let mut used = std::collections::BTreeSet::new();
    let slots = frames(&term.pos, &terms);
    // Round-robin across sentences before exploring a second rotation.
    for round in 0..3 {
        for (frame, members) in &slots {
            if members.first() != Some(&1) || round >= members.len() - 3 {
                continue;
            }
            let mut choices = members[1 + round..4 + round]
                .iter()
                .map(|n| n - 1)
                .collect::<Vec<_>>();
            choices.sort_unstable();
            let plan = json!({"choices":choices,"frame":frame});
            if used.insert(choices) {
                plans.push(plan);
                if plans.len() == 3 {
                    return plans;
                }
            } else if !repeats.contains(&plan) {
                repeats.push(plan);
            }
        }
    }
    plans.extend(repeats.into_iter().take(3 - plans.len()));
    plans
}

#[cfg(test)]
mod tests {
    use super::*;
    fn source(word: &str, equivalent: &str) -> Term {
        Term {
            id: Uuid::now_v7(),
            entry_id: Uuid::now_v7(),
            publication_id: Uuid::now_v7(),
            meaning_id: Uuid::now_v7(),
            level: "A1".into(),
            entry_level: "A1".into(),
            pos: "preposition".into(),
            word: word.into(),
            british_word: word.into(),
            definitions: vec!["正式释义".into()],
            equivalents: vec![equivalent.into()],
            english: vec![],
            examples: vec![],
            conflicts: vec![],
            category: String::new(),
            other_meanings: vec![],
            context_only: true,
            default_label: equivalent.into(),
        }
    }
    #[test]
    fn never_borrow_a_temporal_gloss_for_a_spatial_slot() {
        let in_space = source("in", "在……里");
        let in_time = source("in", "在……期间");
        let slot = SLOTS
            .iter()
            .find(|s| s.frame.contains("two large boxes"))
            .unwrap();
        assert_eq!(attested(&in_space, slot), Some("在……里".into()));
        assert!(attested(&in_time, slot).is_none());
        let others = [
            source("on", "在……上"),
            source("between", "之间"),
            source("beside", "在……旁边"),
        ];
        assert!(!patterns(&in_space, &others).is_empty());
        assert!(patterns(&in_time, &others).is_empty());
        assert!(patterns(&in_space, &others[..2]).is_empty());
    }
    #[test]
    fn quantifier_slots_support_multiple_combinations_without_changing_the_stem() {
        let mut terms = Vec::new();
        for (word, label) in [
            ("several", "几个"),
            ("most", "大多数"),
            ("each", "每个"),
            ("both", "两者"),
            ("all", "所有人"),
        ] {
            let mut t = source(word, label);
            t.pos = "pronoun".into();
            terms.push(t)
        }
        let choices = patterns(&terms[0], &terms[1..]);
        let distinct: std::collections::HashSet<_> =
            choices.iter().map(|p| p["choices"].to_string()).collect();
        assert!(
            distinct.len() >= 2,
            "should not repeatedly test the same three peers"
        );
    }

    #[test]
    fn directional_slots_distinguish_lexical_gloss_from_a_character_in_an_explanation() {
        let mut through = source("through", "穿过");
        through.other_meanings = vec!["从头到尾；完全".into()];
        let from = source("from", "从");
        assert!(through.distinct(&from));
        through.other_meanings.push("从；自".into());
        assert!(!through.distinct(&from));
        let mut time = source("from", "从");
        time.definitions = vec!["用于表示某事开始的时间".into()];
        let movement = SLOTS
            .iter()
            .find(|s| {
                s.pos == "preposition"
                    && s.frame.contains("walked")
                    && s.entries.contains_key("from")
            })
            .unwrap();
        assert_eq!(attested(&time, movement), None);
        time.definitions = vec!["用于表示某事物的起点或来源".into()];
        assert_eq!(attested(&time, movement), Some("从".into()));
        let into = source("into", "进入");
        assert!(!into.distinct(&source("go", "进入里面")));
    }

    #[test]
    fn unverified_and_cross_region_references_are_not_candidates() {
        let slot = SLOTS
            .iter()
            .find(|s| s.frame.contains("two large boxes"))
            .unwrap();
        let mut row = source("on", "在……上");
        row.definitions.clear();
        assert!(attested(&row, slot).is_none());
        let mut row = source("on", "在……上");
        row.british_word = "under".into();
        assert!(attested(&row, slot).is_none());
    }
}
