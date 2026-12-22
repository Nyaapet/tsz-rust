use super::{dto::*, invalid, source_changed};
use crate::{
    error::AppError,
    learning_tasks::repository::Tx,
    lexicon::{
        dto::{Dialect, WordConcreteFormV3, WordDefinitionV3},
        published,
    },
    platform::text::key_v1,
};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

/// Only the current eligible native publication can provide sense-specific translations.
pub(crate) async fn sense_equivalents(
    tx: &mut Tx<'_>,
    publications: &[Uuid],
) -> Result<HashMap<(Uuid, Uuid), Vec<String>>, AppError> {
    if publications.is_empty() {
        return Ok(HashMap::new());
    }
    // Only these two static view names can enter the query. Keep the
    // eligibility probe correlated with each requested publication.
    let view = if published::private_scope(tx).await? {
        "private_practice.current_publications"
    } else {
        "learning_source.current_publications"
    };
    let rows: Vec<(Uuid, Uuid, String)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT p.id,(s->>'id')::uuid,t->>'text' FROM lexicon_next.publications p
         JOIN lexicon_next.entries e ON e.id=p.entry_id
         CROSS JOIN LATERAL jsonb_array_elements(p.snapshot#>'{{draft,senses}}') s
         CROSS JOIN LATERAL jsonb_array_elements(s->'equivalents') t
         WHERE p.id=ANY($1)
         AND EXISTS (SELECT FROM {view} eligible WHERE eligible.entry_id=p.entry_id
             AND eligible.publication_id=p.id AND eligible.is_next AND eligible.teaching_eligible OFFSET 0)
         AND t->>'locale'=e.medium_locale AND t->>'text' IS NOT NULL
         ORDER BY p.id,s->>'id',t->>'text'"
    )))
    .bind(publications)
    .fetch_all(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    let mut result = HashMap::<_, Vec<_>>::new();
    for (publication, sense, text) in rows {
        if crate::learning_tasks::question::chinese_prompt(&text) {
            result.entry((publication, sense)).or_default().push(text);
        }
    }
    Ok(result)
}

pub fn validate_context(level: &str, profile: &str) -> Result<(), AppError> {
    if !crate::cefr::LEVELS.contains(&level) || !["BrE", "AmE"].contains(&profile) {
        return Err(invalid("级别或英美档位无效"));
    }
    Ok(())
}
fn rank(level: &str) -> usize {
    crate::cefr::rank(level).unwrap_or(usize::MAX)
}
pub async fn candidates(
    tx: &mut Tx<'_>,
    ids: &[Uuid],
    level: &str,
    profile: &str,
) -> Result<Vec<QuestionCandidate>, AppError> {
    candidates_for(
        tx,
        ids,
        level,
        profile,
        published::LearningSourceUse::NewQuestion,
    )
    .await
}

pub(super) async fn candidates_for(
    tx: &mut Tx<'_>,
    ids: &[Uuid],
    level: &str,
    profile: &str,
    usage: published::LearningSourceUse,
) -> Result<Vec<QuestionCandidate>, AppError> {
    Ok(
        project_candidates(tx, ids, level, profile, usage, &HashSet::new())
            .await?
            .regular,
    )
}

#[derive(Default)]
pub(crate) struct CandidateRows {
    pub(crate) higher_senses: HashSet<Uuid>,
    pub(crate) regular: Vec<QuestionCandidate>,
    pub(crate) structured_positives: HashMap<(QuestionSource, String), QuestionCandidate>,
}

pub(crate) async fn catalogue_candidates(
    tx: &mut Tx<'_>,
    ids: &[Uuid],
    profile: &str,
    structured_entries: &HashSet<Uuid>,
) -> Result<CandidateRows, AppError> {
    project_candidates(
        tx,
        ids,
        "C2",
        profile,
        published::LearningSourceUse::NewQuestion,
        structured_entries,
    )
    .await
}

fn spellings<'a>(forms: impl Iterator<Item = &'a WordConcreteFormV3>) -> Vec<String> {
    let mut spellings: Vec<_> = forms
        .flat_map(|f| f.regional_variants.variants())
        .map(|v| v.spelling.trim())
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    spellings.sort();
    spellings.dedup();
    spellings
}

async fn project_candidates(
    tx: &mut Tx<'_>,
    ids: &[Uuid],
    level: &str,
    profile: &str,
    usage: published::LearningSourceUse,
    structured_entries: &HashSet<Uuid>,
) -> Result<CandidateRows, AppError> {
    validate_context(level, profile)?;
    let publications = published::read_learning_in(tx, ids).await?;
    let mut allowed: Vec<_> = publications.values().filter(|p| usage.accepts(p)).collect();
    allowed.sort_unstable_by_key(|p| p.entry_id);
    project_documents(allowed, level, profile, structured_entries)
}

pub(crate) fn project_documents(
    allowed: Vec<&published::CurrentPublication>,
    level: &str,
    profile: &str,
    structured_entries: &HashSet<Uuid>,
) -> Result<CandidateRows, AppError> {
    project_candidates_for_use(allowed, level, profile, structured_entries, false)
}

/// Keep context-bound definitions private to the skill generator. They are never
/// ordinary bank answers, exported entries or general purpose distractors.
pub(crate) fn skill_documents(
    allowed: Vec<&published::CurrentPublication>,
    level: &str,
    profile: &str,
) -> Result<CandidateRows, AppError> {
    project_candidates_for_use(allowed, level, profile, &HashSet::new(), true)
}

fn project_candidates_for_use(
    allowed: Vec<&published::CurrentPublication>,
    level: &str,
    profile: &str,
    structured_entries: &HashSet<Uuid>,
    skill: bool,
) -> Result<CandidateRows, AppError> {
    let dialect = if profile == "BrE" {
        Dialect::Uk
    } else {
        Dialect::Us
    };
    let mut result = CandidateRows::default();
    for publication in allowed {
        let id = publication.entry_id;
        let project_structured = structured_entries.contains(&id);
        let content = publication.question_content(Some(profile))?;
        for pos in &content.forms.pos {
            let Some(meanings) = content.meanings.pos.iter().find(|m| m.pos_id == pos.pos_id)
            else {
                continue;
            };
            for sense in &meanings.senses {
                if sense.level != "Pre-A1"
                    && sense.definitions.iter().any(
                        |d| matches!(d,WordDefinitionV3::ZhDefinition{level,..} if level=="Pre-A1"),
                    )
                {
                    result.higher_senses.insert(sense.id);
                }
                if (sense.depends_on_context && !project_structured && !skill)
                    || ((skill || level == "Pre-A1")
                        && !crate::cefr::within_level(&sense.level, level))
                {
                    continue;
                }
                let forms: Vec<_> = pos
                    .forms
                    .iter()
                    .filter(|form| {
                        !content.excluded_form_ids.contains(&form.id)
                            && (project_structured || form.form_type.as_str() == "base")
                            && published::allowed_form_senses(pos, &content.meanings, form.id)
                                .any(|s| s.id == sense.id)
                    })
                    .collect();
                let accepted = spellings(
                    forms
                        .iter()
                        .copied()
                        .filter(|f| f.form_type.as_str() == "base"),
                );
                if accepted.len() > 30 {
                    continue;
                }

                for definition in &sense.definitions {
                    let WordDefinitionV3::ZhDefinition {
                        id: definition_id,
                        content: text,
                        level: definition_level,
                        grammar_structure_id,
                        ..
                    } = definition
                    else {
                        continue;
                    };
                    if rank(definition_level) > rank(level) || text.text().trim().is_empty() {
                        continue;
                    }
                    let structured = project_structured && grammar_structure_id.is_some();
                    if sense.depends_on_context && !structured && !skill {
                        continue;
                    }
                    for form in &forms {
                        let regular = (!sense.depends_on_context || skill)
                            && form.form_type.as_str() == "base";
                        if !regular && !structured {
                            continue;
                        }
                        // The lexical base conveys dictionary evidence for inflected forms.
                        let accepted = if accepted.is_empty() && !regular {
                            spellings(std::iter::once(*form))
                        } else {
                            accepted.clone()
                        };
                        let source = QuestionSource {
                            entry_id: id,
                            publication_id: publication.publication_id,
                            pos_id: pos.pos_id,
                            sense_id: sense.id,
                            definition_id: *definition_id,
                            form_id: form.id,
                        };
                        let mut other_definitions = content
                            .meanings
                            .pos
                            .iter()
                            .flat_map(|p| &p.senses)
                            .flat_map(|s| &s.definitions)
                            .filter_map(|d| match d {
                                WordDefinitionV3::ZhDefinition { id, content, .. }
                                    if id != definition_id =>
                                {
                                    Some(content.text().trim().to_owned())
                                }
                                _ => None,
                            })
                            .filter(|s| !s.is_empty())
                            .chain(publication.known_equivalents().map(str::to_owned))
                            .collect::<Vec<_>>();
                        // Preserve fingerprints of existing candidates. Only compact a
                        // reviewed publication's exclusion list if it would be rejected.
                        if publication.is_next && other_definitions.len() > 100 {
                            let mut keys = std::collections::HashSet::from([key_v1(text.text())]);
                            other_definitions.retain(|text| keys.insert(key_v1(text)));
                        }
                        if other_definitions.len() > 100
                            || accepted.len() > 30
                            || !accepted
                                .iter()
                                .all(|s| crate::learning_tasks::question::english_spelling(s))
                            || !crate::learning_tasks::question::chinese_prompt(text.text())
                        {
                            continue;
                        }
                        // Including the publication prevents rebinding a reference after republish.
                        let candidate_ref = Sha256::digest(
                            serde_json::to_vec(&source).map_err(AppError::internal)?,
                        )
                        .iter()
                        .map(|b| format!("{b:02x}"))
                        .collect();
                        let candidate = QuestionCandidate {
                            candidate_ref,
                            source,
                            content_fingerprint: String::new(),
                            spelling: String::new(),
                            part_of_speech: pos.pos.trim().to_owned(),
                            level: definition_level.clone(),
                            definition: text.text().trim().to_owned(),
                            other_definitions,
                            accepted_spellings: accepted,
                            answer_profile: profile.into(),
                            form_type: form.form_type.as_str().into(),
                            teaching_eligible: true,
                        };
                        let regional = form.regional_variants.variants();
                        for (index, v) in regional
                            .iter()
                            .filter(|v| v.dialect == dialect || v.dialect == Dialect::Common)
                            .enumerate()
                        {
                            if index > 0 && !structured {
                                break;
                            }
                            let spelling = v.spelling.trim();
                            if !crate::learning_tasks::question::english_spelling(spelling) {
                                continue;
                            }
                            let mut candidate = candidate.clone();
                            candidate.spelling = spelling.to_owned();
                            let mut hash = Sha256::new();
                            hash.update(
                                serde_json::to_vec(&candidate).map_err(AppError::internal)?,
                            );
                            if publication.is_next {
                                hash.update(publication.archive_generation.to_be_bytes());
                            }
                            candidate.content_fingerprint =
                                hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
                            if regular && index == 0 {
                                result.regular.push(candidate.clone());
                            }
                            if structured {
                                result.structured_positives.insert(
                                    (candidate.source.clone(), candidate.spelling.clone()),
                                    candidate,
                                );
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(result)
}
pub async fn read(
    tx: &mut Tx<'_>,
    item: &QuestionEntryRead,
) -> Result<QuestionCandidate, AppError> {
    let items = candidates(tx, &[item.source.entry_id], "C2", &item.answer_profile).await?;
    items
        .into_iter()
        .find(|c| c.source == item.source && c.candidate_ref == item.candidate_ref)
        .ok_or_else(source_changed)
}
pub async fn recheck(tx: &mut Tx<'_>, candidate: &QuestionCandidate) -> Result<(), AppError> {
    let fresh = read(
        tx,
        &QuestionEntryRead {
            candidate_ref: candidate.candidate_ref.clone(),
            source: candidate.source.clone(),
            answer_profile: candidate.answer_profile.clone(),
        },
    )
    .await?;
    if fresh != *candidate {
        return Err(source_changed());
    }
    Ok(())
}
pub async fn validate_question(
    tx: &mut Tx<'_>,
    content: &BankQuestionContent,
) -> Result<(), AppError> {
    validate_content(content)?;
    for option in &content.options {
        recheck(tx, &option.candidate).await?;
    }
    Ok(())
}

/// Validate the same four options per question, projecting each current entry
/// only once for this batch. The publication locks are held until commit.
pub(crate) async fn validate_batch(
    tx: &mut Tx<'_>,
    contents: &[&BankQuestionContent],
    profile: &str,
) -> Result<(), AppError> {
    if batch_validity(tx, contents, profile)
        .await?
        .into_iter()
        .all(|valid| valid)
    {
        return Ok(());
    }
    Err(source_changed())
}

pub(crate) async fn batch_validity(
    tx: &mut Tx<'_>,
    contents: &[&BankQuestionContent],
    profile: &str,
) -> Result<Vec<bool>, AppError> {
    let mut ids = Vec::new();
    for content in contents {
        validate_content(content)?;
        if content.answer_profile != profile {
            return Err(source_changed());
        }
        ids.extend(content.options.iter().map(|o| o.candidate.source.entry_id));
    }
    ids.sort_unstable();
    ids.dedup();
    let current = candidates(tx, &ids, "C2", profile).await?;
    Ok(contents
        .iter()
        .map(|content| {
            content
                .options
                .iter()
                .all(|option| current.contains(&option.candidate))
        })
        .collect())
}

pub(crate) fn validate_content(content: &BankQuestionContent) -> Result<(), AppError> {
    validate_context(&content.question_level, &content.answer_profile)?;
    if content.prompt.trim().is_empty()
        || content.prompt.chars().count() > 2000
        || content.explanation.trim().is_empty()
        || content.explanation.chars().count() > 2000
        || content.options.len() != 4
    {
        return Err(invalid("需要题干、解析和四个选项"));
    }
    let mut ids = std::collections::HashSet::new();
    let mut spellings = std::collections::HashSet::new();
    let mut entries = std::collections::HashSet::new();
    let mut accepted_keys = std::collections::HashSet::new();
    for option in &content.options {
        if !["A", "B", "C", "D"].contains(&option.option_id.as_str())
            || !ids.insert(&option.option_id)
            || !spellings.insert(key_v1(&option.candidate.spelling))
            || !entries.insert(option.candidate.source.entry_id)
            || option.candidate.part_of_speech != content.target.part_of_speech
            || option.explanation.trim().is_empty()
            || option.explanation.chars().count() > 2000
            || option.candidate.answer_profile != content.answer_profile
            || rank(&option.candidate.level) > rank(&content.question_level)
        {
            return Err(invalid("四个选项须来自不同词条且词形、档位与级别有效"));
        }
        let keys: std::collections::HashSet<_> = option
            .candidate
            .accepted_spellings
            .iter()
            .chain(std::iter::once(&option.candidate.spelling))
            .map(|s| key_v1(s))
            .collect();
        if keys.iter().any(|key| accepted_keys.contains(key)) {
            return Err(invalid("选项之间存在相同的有效拼写"));
        }
        accepted_keys.extend(keys);
        if option.option_id != content.correct_option_id
            && option
                .candidate
                .other_definitions
                .iter()
                .chain(std::iter::once(&option.candidate.definition))
                .any(|d| key_v1(d) == key_v1(&content.target.definition))
        {
            return Err(invalid("干扰项也具有目标释义"));
        }
    }
    let correct = content
        .options
        .iter()
        .find(|o| o.option_id == content.correct_option_id)
        .ok_or_else(|| invalid("正确项无效"))?;
    if correct.candidate != content.target {
        return Err(invalid("正确项必须是委托目标"));
    }
    if content
        .target
        .accepted_spellings
        .iter()
        .chain(std::iter::once(&content.target.spelling))
        .any(|s| crate::learning_tasks::question::leaks(&content.prompt, &key_v1(s)))
    {
        return Err(invalid("题干泄露正确词形"));
    }
    Ok(())
}

/// Published synonym links are exclusion evidence, including links from another sense.
pub async fn synonym_refs(
    tx: &mut Tx<'_>,
    entry: Uuid,
) -> Result<
    (
        std::collections::HashSet<Uuid>,
        std::collections::HashSet<String>,
    ),
    AppError,
> {
    let publications = published::read_learning_in(tx, &[entry]).await?;
    published_synonyms(publications.get(&entry))
}

pub(crate) fn published_synonyms(
    publication: Option<&published::CurrentPublication>,
) -> Result<(HashSet<Uuid>, HashSet<String>), AppError> {
    let mut ids = std::collections::HashSet::new();
    let mut words = std::collections::HashSet::new();
    if let Some(p) = publication {
        let content = p.content_v3()?;
        for relation in content
            .meanings
            .pos
            .iter()
            .flat_map(|p| &p.senses)
            .flat_map(|s| &s.relations)
            .filter(|r| r.relation == "synonym")
        {
            if let Some(id) = relation.target_word_id {
                ids.insert(id);
            }
            if let Some(word) = relation
                .target_headword
                .as_ref()
                .or(relation.pending_target_headword.as_ref())
            {
                words.insert(key_v1(word));
            }
        }
    }
    Ok((ids, words))
}
