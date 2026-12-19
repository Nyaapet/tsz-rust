use crate::{
    error::AppError,
    learning_tasks::{
        dto::LearningContext,
        question::{
            Candidate, LearningSource, build_with_policy, definition_text, english_spelling, leaks,
            normalize_answer_v1,
            structured::{MeaningSelections, within_level},
        },
    },
    lexicon::{
        dto::{Dialect, WordDefinitionV3},
        published::allowed_form_senses,
    },
};
use std::collections::HashSet;

fn form_label(kind: &str) -> Option<&'static str> {
    Some(match kind {
        "past_tense" => "过去式",
        "past_participle" => "过去分词",
        "present_participle" => "现在分词",
        "third_person_singular" => "第三人称单数",
        "plural" => "复数",
        "comparative" => "比较级",
        "superlative" => "最高级",
        _ => return None,
    })
}

pub(super) fn masked(text: &str, word: &str) -> Option<String> {
    let folded = text.to_ascii_lowercase();
    let needle = word.to_ascii_lowercase();
    let mut spans = folded.match_indices(&needle).filter(|(start, _)| {
        let edge = |c: char| c.is_alphanumeric() || matches!(c, '-' | '\'' | '’' | '_');
        !text[..*start].chars().next_back().is_some_and(edge)
            && !text[*start + word.len()..].chars().next().is_some_and(edge)
    });
    let (at, _) = spans.next()?;
    if spans.next().is_some() || word.len() == text.trim().len() {
        return None;
    }
    Some(format!("{}____{}", &text[..at], &text[at + word.len()..]))
}

pub(super) fn expand(
    sources: &[LearningSource],
    ctx: &LearningContext,
    selections: &MeaningSelections,
) -> Result<Vec<Candidate>, AppError> {
    let mut out = vec![];
    let mut seen = HashSet::new();
    let mut prompts = HashSet::new();
    let dialect = if ctx.english_variant == "BrE" {
        Dialect::Uk
    } else {
        Dialect::Us
    };
    for source in sources {
        let selection = selections.get(&(source.wordlist_id, source.entry_id));
        if selection.is_some_and(|s| s.publication_id != source.publication_id) {
            continue;
        }
        let base = build_with_policy(std::slice::from_ref(source), ctx, false, true)?;
        for c in base.candidates {
            let Some(pos) = source
                .content
                .forms
                .pos
                .iter()
                .find(|p| Some(p.pos_id) == c.pos_id)
            else {
                continue;
            };
            let Some(meanings) = source
                .content
                .meanings
                .pos
                .iter()
                .find(|m| m.pos_id == pos.pos_id)
            else {
                continue;
            };
            let Some(sense) = meanings.senses.iter().find(|s| Some(s.id) == c.sense_id) else {
                continue;
            };
            let mut clues: Vec<_> = sense
                .definitions
                .iter()
                .filter_map(|d| {
                    let WordDefinitionV3::ZhDefinition {
                        level,
                        grammar_structure_id,
                        ..
                    } = d
                    else {
                        return None;
                    };
                    let (id, zh) = definition_text(d)?;
                    (within_level(level, &ctx.cefr_level)
                        && selection.is_none_or(|s| s.definition_ids.contains(&id)))
                    .then_some((id, zh, *grammar_structure_id))
                })
                .collect();
            clues.sort_by_key(|(_, zh, _)| zh.chars().count());
            if clues.is_empty() {
                continue;
            }
            for form in &pos.forms {
                if source.content.excluded_form_ids.contains(&form.id)
                    || !allowed_form_senses(pos, &source.content.meanings, form.id)
                        .any(|s| s.id == sense.id)
                {
                    continue;
                }
                let mut answer = c.answer.clone();
                answer.post_answer_form = true;
                answer.answers.clear();
                answer.keys.clear();
                for variant in form.regional_variants.variants() {
                    if (variant.dialect == Dialect::Common || variant.dialect == dialect)
                        && let Some((display, key)) = normalize_answer_v1(variant.spelling)
                        && english_spelling(&display)
                        && !answer.keys.contains(&key)
                    {
                        answer.keys.push(key);
                        answer.answers.push(display);
                    }
                }
                if answer.keys.is_empty() {
                    continue;
                }
                if let Some(label) = form_label(&form.form_type) {
                    let prompt = format!("{} · {}", c.answer.answers[0], label);
                    if !answer.keys.iter().any(|k| leaks(&prompt, k))
                        && seen.insert((source.entry_id, pos.pos_id, form.id))
                    {
                        let mut q = c.clone();
                        q.prompt.definition = prompt;
                        q.definition_id = Some(clues[0].0);
                        q.answer = answer.clone();
                        q.form_ids = vec![form.id];
                        q.unit_key.push_str(&format!(":form:{}", form.id));
                        out.push(q);
                    }
                }
                if sense.depends_on_context {
                    continue;
                }
                for &(def, zh, structure) in &clues {
                    let Some(frame) = meanings
                        .grammar_structures
                        .iter()
                        .find(|g| Some(g.id) == structure)
                    else {
                        continue;
                    };
                    let Some(v) = frame
                        .variants
                        .iter()
                        .find(|v| v.dialect == dialect)
                        .or_else(|| frame.variants.iter().find(|v| v.dialect == Dialect::Common))
                    else {
                        continue;
                    };
                    let text = v.content.text().trim();
                    if text.contains(" / ") {
                        continue;
                    }
                    let mut matches = answer.answers.iter().filter_map(|word| masked(text, word));
                    let Some(blank) = matches.next() else {
                        continue;
                    };
                    if matches.next().is_some() {
                        continue;
                    }
                    let prompt = format!("{zh} · {blank}");
                    if answer
                        .keys
                        .iter()
                        .chain(&c.answer.keys)
                        .any(|k| leaks(&prompt, k))
                        || !prompts.insert((source.entry_id, prompt.clone()))
                    {
                        continue;
                    }
                    let mut q = c.clone();
                    q.form_ids = vec![form.id];
                    q.definition_id = Some(def);
                    q.prompt.definition = prompt;
                    q.answer = answer.clone();
                    q.answer.full_structure = Some(text.to_owned());
                    q.unit_key
                        .push_str(&format!(":frame:{}:{}", frame.id, form.id));
                    out.push(q);
                }
            }
        }
    }
    Ok(out)
}

#[test]
fn skill_phrase_has_whole_boundaries() {
    assert_eq!(
        masked("to look after someone", "look after").as_deref(),
        Some("to ____ someone")
    );
    for text in [
        "to overlook after",
        "look aftershock",
        "look after or look after",
        "look after",
    ] {
        assert!(masked(text, "look after").is_none())
    }
}
