use crate::lexicon::dto::RichTextPhonemeAlphabet;
use std::collections::{HashMap, HashSet};

use serde::de::DeserializeOwned;
use serde_json::{Map, Value};
use unicode_normalization::UnicodeNormalization;
use uuid::Uuid;

use crate::{
    error::{AppError, ErrorCode},
    lexicon::dto::{
        Dialect, DialectModeV3, DialectRulesV3, DialectVariantRichTextSlotV3,
        DraftFormsStepContentV3, DraftMeaningsStepContentV3, DraftNodeLocation,
        DraftValidationIssue, EnglishTextV3, FormGroupScopeV3, PersistedWordStep, RichText,
        RichTextV2V3, RichTextV3, RichTextVariantV3, SentenceTranslationBandV3, StepSaveIntent,
        TranslationLanguageV3, V3DraftNodeLocation, V3DraftValidationIssue, V3ValidationIssueCode,
        VoiceProfileV3, WordConcreteFormV3, WordDefinitionV3, WordFormTypeV3,
        WordRegionalVariantsV3, WordSentenceTranslationV3,
    },
    lexicon::validation::MAX_ENTRY_NODES,
    lexicon::{normalization::MAX_HEADWORD_CODEPOINTS, rich_text::MAX_RICH_TEXT_CODEPOINTS},
    speech::{MAX_SPEECH_RATE_PERCENT, MIN_SPEECH_RATE_PERCENT},
};

/// V3 是唯一受支持的内容格式。缺 `schema_version` 的历史请求体与 `schema_version: 2`
/// 都在这里被拒，两者用不同的错误码区分「没带版本」和「带了不受支持的版本」。
pub(crate) fn require_schema_version_3(value: &Value) -> Result<(), AppError> {
    let Some(raw) = value.get("schema_version") else {
        return Err(AppError::unprocessable(
            ErrorCode::InvalidRequestBody,
            "schema_version is required",
        ));
    };
    let Some(number) = raw.as_number() else {
        return Err(AppError::unprocessable(
            ErrorCode::InvalidRequestBody,
            "schema_version must be integer 3",
        ));
    };
    match number.as_u64() {
        Some(3) => Ok(()),
        Some(_) => Err(AppError::unprocessable(
            ErrorCode::UnsupportedSchemaVersion,
            "unsupported schema_version",
        )),
        None if number.as_i64().is_some() => Err(AppError::unprocessable(
            ErrorCode::UnsupportedSchemaVersion,
            "unsupported schema_version",
        )),
        _ => Err(AppError::unprocessable(
            ErrorCode::InvalidRequestBody,
            "schema_version must be integer 3",
        )),
    }
}

pub(crate) fn decode_request<T: DeserializeOwned>(value: Value) -> Result<T, AppError> {
    serde_json::from_value(value)
        .map_err(|_| AppError::unprocessable(ErrorCode::InvalidRequestBody, "invalid request body"))
}

pub(crate) fn decode_v3_forms_request<T: DeserializeOwned>(value: Value) -> Result<T, AppError> {
    let issues = raw_forms_issues(&value);
    if !issues.is_empty() {
        return Err(contract_validation_error(&issues));
    }
    if let Some(content) = value.get("content")
        && content.get("forms_format").is_some()
    {
        let shared: crate::lexicon::dto::SharedFormsStepContentV3 =
            decode_request(content.clone())?;
        shared
            .resolve()
            .map_err(crate::lexicon::shared_forms::MappingError::into_app_error)?;
    }
    decode_request(value)
}

pub(crate) fn decode_v3_meanings_request<T: DeserializeOwned>(value: Value) -> Result<T, AppError> {
    let mut issues = Vec::new();
    collect_forbidden_fields(
        &value,
        &[
            "group_id",
            "form_id",
            "headwords",
            "sort_order",
            "associations",
            "associations_state",
            "target_headword",
            "target_gloss",
            "resolved_pos",
            "resolved_form_type",
        ],
        &mut issues,
        None,
    );
    if !issues.is_empty() {
        return Err(contract_validation_error(&issues));
    }
    decode_request(value)
}

pub(crate) fn require_positive_revision(field: &'static str, value: i64) -> Result<(), AppError> {
    if value < 1 {
        return Err(AppError::validation(
            ErrorCode::InvalidRequestBody,
            field,
            format!("{field} must be at least 1"),
        )
        .with_detail_template(crate::i18n::errors::DetailTemplate::PositiveRevision { field }));
    }
    Ok(())
}

pub(crate) fn contract_validation_error(issues: &[DraftValidationIssue]) -> AppError {
    AppError::unprocessable(ErrorCode::ValidationFailed, "V3 contract validation failed")
        .with_v3_field_issues(issues.iter().map(v3_issue).collect())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SpellingAudioOwner {
    Shared,
    RegionalVariant,
}

pub(crate) fn validate_forms(
    content: &DraftFormsStepContentV3,
    intent: StepSaveIntent,
) -> Vec<DraftValidationIssue> {
    validate_forms_with_audio_owner(content, intent, SpellingAudioOwner::Shared)
}

pub(crate) fn validate_next_publication_forms(
    content: &DraftFormsStepContentV3,
) -> Vec<DraftValidationIssue> {
    validate_forms_with_audio_owner(
        content,
        StepSaveIntent::Complete,
        SpellingAudioOwner::RegionalVariant,
    )
}

fn validate_forms_with_audio_owner(
    content: &DraftFormsStepContentV3,
    intent: StepSaveIntent,
    audio_owner: SpellingAudioOwner,
) -> Vec<DraftValidationIssue> {
    let complete = intent == StepSaveIntent::Complete;
    let mut issues = Vec::new();
    let mut node_roles = HashMap::<Uuid, &'static str>::new();
    let mut pos_codes = HashSet::new();
    let mut form_owners = HashMap::<Uuid, Uuid>::new();
    let mut form_types = HashMap::<Uuid, WordFormTypeV3>::new();
    let mut membership_counts = HashMap::<Uuid, usize>::new();

    if complete && content.pos.is_empty() {
        let node_id = Uuid::nil();
        issues.push(issue(
            V3ValidationIssueCode::PosRequired,
            "pos",
            node_id,
            "a complete entry requires at least one part of speech",
            location_for(node_id, None, None, None, None, None, None),
        ));
    }

    let node_count = forms_node_count(content);
    if node_count > MAX_ENTRY_NODES {
        let node_id = content.pos.first().map_or_else(Uuid::nil, |pos| pos.pos_id);
        issues.push(issue(
            V3ValidationIssueCode::ContentLimitExceeded,
            "content",
            node_id,
            "entry content exceeds the shared 2000-node limit",
            location_for(node_id, None, None, None, None, None, None),
        ));
    }
    issues.extend(dialect_rule_issues(content, intent, audio_owner));

    for pos in &content.pos {
        register_node(
            &mut node_roles,
            pos.pos_id,
            "forms.pos",
            &mut issues,
            location_for(pos.pos_id, Some(pos.pos_id), None, None, None, None, None),
        );
        if !pos_codes.insert(pos.pos.as_str()) {
            issues.push(issue(
                V3ValidationIssueCode::DuplicatePosCode,
                "pos",
                pos.pos_id,
                "the same POS code cannot appear twice in one entry",
                location_for(pos.pos_id, Some(pos.pos_id), None, None, None, None, None),
            ));
        }
        if complete && pos.form_groups.is_empty() {
            issues.push(issue(
                V3ValidationIssueCode::FormGroupRequired,
                "form_groups",
                pos.pos_id,
                "a complete POS requires at least one form group",
                location_for(pos.pos_id, Some(pos.pos_id), None, None, None, None, None),
            ));
        }
        for form in &pos.forms {
            register_node(
                &mut node_roles,
                form.id,
                "forms.concrete_form",
                &mut issues,
                location_for(
                    form.id,
                    Some(pos.pos_id),
                    None,
                    None,
                    Some(form.id),
                    None,
                    None,
                ),
            );
            if let Some(previous) = form_owners.insert(form.id, pos.pos_id)
                && previous != pos.pos_id
            {
                issues.push(issue(
                    V3ValidationIssueCode::DuplicateNodeId,
                    "id",
                    form.id,
                    "a concrete form ID cannot belong to two POS nodes",
                    location_for(
                        form.id,
                        Some(pos.pos_id),
                        None,
                        None,
                        Some(form.id),
                        None,
                        None,
                    ),
                ));
            }
            if form.form_type != "base" && !crate::lexicon::form_types::valid_code(&form.form_type)
            {
                issues.push(issue(
                    V3ValidationIssueCode::InvalidFormTypeForPartOfSpeech,
                    "form_type",
                    form.id,
                    "form_type is not allowed for this part of speech",
                    location_for(
                        form.id,
                        Some(pos.pos_id),
                        None,
                        None,
                        Some(form.id),
                        None,
                        None,
                    ),
                ));
            }
            form_types.insert(form.id, form.form_type.clone());
            membership_counts.entry(form.id).or_default();
            validate_form_content(form, pos.pos_id, complete, &mut node_roles, &mut issues);
        }
    }

    for pos in &content.pos {
        for (group_index, group) in pos.form_groups.iter().enumerate() {
            let group_location = location_for(
                group.id,
                Some(pos.pos_id),
                Some(group.id),
                None,
                None,
                None,
                None,
            );
            register_node(
                &mut node_roles,
                group.id,
                "forms.form_group",
                &mut issues,
                group_location.clone(),
            );
            // 只有第 1 组必须有原形：它是这个词的落脚点；第 2 组起可只有屈折形。
            // 与空组同样只在 complete 时拦：草稿允许边录边补，发布前必须补齐。
            let group_has_base = group
                .members
                .iter()
                .any(|membership| form_types.get(&membership.form_id) == Some(&"base".to_owned()));
            if complete && group.members.is_empty() {
                issues.push(issue(
                    V3ValidationIssueCode::EmptyFormGroup,
                    "members",
                    group.id,
                    "a complete entry cannot retain an empty form group",
                    group_location,
                ));
            } else if complete && group_index == 0 && !group_has_base {
                issues.push(issue(
                    V3ValidationIssueCode::BaseFormRequiredInGroup,
                    "members",
                    group.id,
                    "the first form group requires at least one base form",
                    group_location,
                ));
            }
            let mut group_forms = HashSet::new();
            for membership in &group.members {
                let membership_location = location_for(
                    membership.id,
                    Some(pos.pos_id),
                    Some(group.id),
                    Some(membership.id),
                    Some(membership.form_id),
                    None,
                    None,
                );
                register_node(
                    &mut node_roles,
                    membership.id,
                    "forms.group_membership",
                    &mut issues,
                    membership_location.clone(),
                );
                if !group_forms.insert(membership.form_id) {
                    issues.push(issue(
                        V3ValidationIssueCode::FormGroupMembershipInvalid,
                        "form_id",
                        membership.id,
                        "the same group cannot reference one form twice",
                        membership_location,
                    ));
                    continue;
                }
                match form_owners.get(&membership.form_id) {
                    Some(owner) if *owner == pos.pos_id => {
                        let count = membership_counts.entry(membership.form_id).or_default();
                        *count += 1;
                        // 英美配置挂在组上：一个词形只能听一个组的规则。
                        if *count > 1 {
                            issues.push(issue(
                                V3ValidationIssueCode::FormGroupMembershipInvalid,
                                "form_id",
                                membership.id,
                                "a concrete form can belong to only one form group",
                                membership_location,
                            ));
                        }
                    }
                    Some(_) => issues.push(issue(
                        V3ValidationIssueCode::FormGroupMembershipInvalid,
                        "form_id",
                        membership.id,
                        "a membership cannot reference a form owned by another POS",
                        membership_location,
                    )),
                    None => issues.push(issue(
                        V3ValidationIssueCode::FormGroupMembershipInvalid,
                        "form_id",
                        membership.id,
                        "membership form_id does not exist in the submitted entry",
                        membership_location,
                    )),
                }
            }
        }
    }

    for pos in &content.pos {
        for form in &pos.forms {
            if membership_counts.get(&form.id).copied().unwrap_or_default() == 0 {
                issues.push(issue(
                    V3ValidationIssueCode::OrphanForm,
                    "id",
                    form.id,
                    "every saved concrete form requires at least one membership",
                    location_for(
                        form.id,
                        Some(pos.pos_id),
                        None,
                        None,
                        Some(form.id),
                        None,
                        None,
                    ),
                ));
            }
        }
    }

    issues
}

pub(crate) fn validate_dialect_rules(
    content: &DraftFormsStepContentV3,
    intent: StepSaveIntent,
) -> Vec<DraftValidationIssue> {
    dialect_rule_issues(content, intent, SpellingAudioOwner::Shared)
}

fn dialect_rule_issues(
    content: &DraftFormsStepContentV3,
    intent: StepSaveIntent,
    audio_owner: SpellingAudioOwner,
) -> Vec<DraftValidationIssue> {
    let mut issues = Vec::new();
    for pos in &content.pos {
        let mut form_rules = HashMap::<Uuid, DialectRulesV3>::new();
        for group in &pos.form_groups {
            if !group.dialect_rules.is_valid() {
                issues.push(issue(
                    V3ValidationIssueCode::DialectRulesInvalid,
                    "dialect_rules",
                    group.id,
                    "distinguish/unified is not a valid dialect rule combination",
                    location_for(
                        group.id,
                        Some(pos.pos_id),
                        Some(group.id),
                        None,
                        None,
                        None,
                        None,
                    ),
                ));
                continue;
            }
            // 一形多组由 membership 校验单独报错；这里只按第一个所属组查形态，免得重复报。
            for membership in &group.members {
                form_rules
                    .entry(membership.form_id)
                    .or_insert(group.dialect_rules);
            }
        }
        for form in &pos.forms {
            // 不属于任何（规则合法的）组的词形没有规则可查：孤儿由 orphan_form 报。
            let Some(rules) = content
                .content_rules(form.id)
                .or_else(|| form_rules.get(&form.id).copied())
            else {
                continue;
            };
            if intent == StepSaveIntent::Complete
                && !regional_variants_match_rules(&form.regional_variants, rules, audio_owner)
            {
                issues.push(issue(
                    V3ValidationIssueCode::InvalidRegionalVariantShape,
                    "regional_variants",
                    form.id,
                    "regional_variants do not match the dialect_rules of the form's group",
                    location_for(
                        form.id,
                        Some(pos.pos_id),
                        None,
                        None,
                        Some(form.id),
                        None,
                        None,
                    ),
                ));
            }
        }
    }
    issues
}

fn spelling_speech_equal(
    left: Option<&crate::lexicon::dto::SpellingSpeechV3>,
    right: Option<&crate::lexicon::dto::SpellingSpeechV3>,
    audio_owner: SpellingAudioOwner,
) -> bool {
    let canonical = |speech: Option<&crate::lexicon::dto::SpellingSpeechV3>| {
        let mut content = speech
            .map(|speech| speech.content.clone())
            .unwrap_or(RichTextV2V3 {
                version: 2,
                text: String::new(),
                annotations: Vec::new(),
            });
        if !crate::lexicon::rich_text::canonicalize_spelling_speech(&mut content) {
            return None;
        }
        // Regional audio is validated on its owning variant. Shared text and pause overrides
        // must still match when comparing unified spelling.
        let shared_audio = speech.filter(|_| audio_owner == SpellingAudioOwner::Shared);
        let mut voices = shared_audio
            .map(|speech| speech.voice_profile.voices.clone())
            .unwrap_or_default();
        if shared_audio.is_none_or(|speech| speech.voice_profile.dubbing.is_none()) {
            voices.sort_by(|left, right| {
                (&left.voice_id, left.version_id).cmp(&(&right.voice_id, right.version_id))
            });
        }
        let mut content_by_accent = speech.and_then(|speech| speech.content_by_accent.clone());
        if let Some(sides) = &mut content_by_accent {
            for content in [&mut sides.uk, &mut sides.us].into_iter().flatten() {
                if !crate::lexicon::rich_text::canonicalize_spelling_speech(content) {
                    return None;
                }
            }
        }
        Some((
            content.annotations,
            content_by_accent,
            voices,
            shared_audio.and_then(|speech| speech.voice_profile.dubbing.clone()),
            shared_audio
                .map(|speech| speech.audio_assets.clone())
                .unwrap_or_default(),
        ))
    };
    canonical(left)
        .zip(canonical(right))
        .is_some_and(|(left, right)| left == right)
}

fn regional_variants_match_rules(
    variants: &WordRegionalVariantsV3,
    rules: DialectRulesV3,
    audio_owner: SpellingAudioOwner,
) -> bool {
    match (rules.spelling_mode, rules.phonetic_mode, variants) {
        (DialectModeV3::Unified, DialectModeV3::Unified, WordRegionalVariantsV3::Common { .. }) => {
            true
        }
        (
            DialectModeV3::Unified,
            DialectModeV3::Distinguish,
            WordRegionalVariantsV3::UkUs { uk, us },
        ) => {
            let canonical = |rich: Option<&RichTextV2V3>| {
                let mut rich = rich.cloned().unwrap_or(RichTextV2V3 {
                    version: 2,
                    text: uk.spelling.clone(),
                    annotations: Vec::new(),
                });
                crate::lexicon::rich_text::canonicalize_spelling(&mut rich)
                    .then_some(rich.annotations)
            };
            uk.spelling == us.spelling
                && uk.is_regular == us.is_regular
                && spelling_speech_equal(
                    uk.spelling_speech.as_deref(),
                    us.spelling_speech.as_deref(),
                    audio_owner,
                )
                && canonical(uk.spelling_rich.as_ref())
                    .zip(canonical(us.spelling_rich.as_ref()))
                    .is_some_and(|(left, right)| left == right)
        }
        (
            DialectModeV3::Distinguish,
            DialectModeV3::Distinguish,
            WordRegionalVariantsV3::UkUs { .. },
        ) => true,
        (
            DialectModeV3::Distinguish,
            DialectModeV3::Distinguish,
            WordRegionalVariantsV3::UkUsMany { uk, us },
        ) => !uk.is_empty() && !us.is_empty() && uk.len() <= 2000 && us.len() <= 2000,
        _ => false,
    }
}

/// 词义与变化组的绑定。结构性错误两个 intent 都拦；「专用组必须被绑定」与
/// 「未绑定的词义所在词性要有通用组」只在 complete / 发布时拦，草稿允许先建组后绑定。
pub(crate) fn validate_sense_form_groups(
    forms: &DraftFormsStepContentV3,
    meanings: &DraftMeaningsStepContentV3,
    intent: StepSaveIntent,
) -> Vec<DraftValidationIssue> {
    validate_form_group_bindings(
        forms,
        meanings.pos.iter().flat_map(|pos| {
            pos.senses
                .iter()
                .map(|sense| (Some(pos.pos_id), sense.id, sense.bound_form_group_ids()))
        }),
        intent,
    )
}

pub(crate) fn validate_form_group_bindings<'a>(
    forms: &DraftFormsStepContentV3,
    bindings: impl IntoIterator<Item = (Option<Uuid>, Uuid, &'a [Uuid])>,
    intent: StepSaveIntent,
) -> Vec<DraftValidationIssue> {
    let complete = intent == StepSaveIntent::Complete;
    let mut issues = Vec::new();
    let mut bound_groups = HashSet::new();
    for (pos_id, sense_id, bindings) in bindings {
        let form_pos = forms.pos.iter().find(|pos| Some(pos.pos_id) == pos_id);
        let groups = form_pos.map_or(&[][..], |pos| pos.form_groups.as_slice());
        let has_general_group = groups
            .iter()
            .any(|group| group.scope == FormGroupScopeV3::General);
        if bindings.len() > 2000 {
            issues.push(meanings_issue(
                V3ValidationIssueCode::SenseFormGroupInvalid,
                "form_group_id",
                sense_id,
                "too many form group bindings",
            ));
        }
        let mut seen = HashSet::new();
        for &group_id in bindings {
            if seen.insert(group_id)
                && groups
                    .iter()
                    .any(|group| group.id == group_id && group.scope == FormGroupScopeV3::Dedicated)
            {
                bound_groups.insert(group_id);
            } else {
                issues.push(meanings_issue(
                    V3ValidationIssueCode::SenseFormGroupInvalid,
                    "form_group_id",
                    sense_id,
                    "form groups must be distinct dedicated groups of the same part of speech",
                ));
            }
        }
        if bindings.is_empty() && complete && form_pos.is_some() && !has_general_group {
            issues.push(meanings_issue(
                V3ValidationIssueCode::SenseFormGroupRequired,
                "form_group_id",
                sense_id,
                "a meaning without a dedicated form group requires a general form group in its part of speech",
            ));
        }
    }
    if complete {
        for pos in &forms.pos {
            for group in &pos.form_groups {
                if group.scope == FormGroupScopeV3::Dedicated && !bound_groups.contains(&group.id) {
                    issues.push(issue(
                        V3ValidationIssueCode::DedicatedFormGroupUnused,
                        "scope",
                        group.id,
                        "a dedicated form group must be bound by at least one meaning",
                        location_for(
                            group.id,
                            Some(pos.pos_id),
                            Some(group.id),
                            None,
                            None,
                            None,
                            None,
                        ),
                    ));
                }
            }
        }
    }
    issues
}

pub(crate) fn validate_meanings(
    content: &DraftMeaningsStepContentV3,
    intent: StepSaveIntent,
) -> Vec<DraftValidationIssue> {
    let complete = intent == StepSaveIntent::Complete;
    let mut issues = Vec::new();
    let node_count = meanings_node_count(content);
    if node_count > MAX_ENTRY_NODES {
        let node_id = content
            .pos
            .first()
            .map(|pos| pos.pos_id)
            .or_else(|| content.sense_groups.first().map(|group| group.id))
            .unwrap_or_else(Uuid::nil);
        issues.push(meanings_limit_issue(
            node_id,
            "content",
            "entry content exceeds the shared 2000-node limit",
        ));
    }
    for group in &content.sense_groups {
        if let Some(rich) = &group.name_en_rich {
            validate_rich_text_limits(rich, group.id, "name_en", &mut issues);
            let valid = serde_json::to_value(rich)
                .ok()
                .and_then(|value| serde_json::from_value::<RichText>(value).ok())
                .is_some_and(|value| crate::lexicon::rich_text::is_valid(&value));
            if rich.text() != group.name_en || !valid {
                issues.push(meanings_issue(
                    V3ValidationIssueCode::MeaningsStorageUnsafe,
                    "name_en",
                    group.id,
                    "meaning group rich text must match name_en and contain valid annotations",
                ));
            }
        }
        validate_voice_profile(group.voice_profile.as_ref(), group.id, &mut issues);

        for (field, value) in [("name_zh", &group.name_zh), ("name_en", &group.name_en)] {
            if value.chars().count() > MAX_HEADWORD_CODEPOINTS {
                issues.push(meanings_limit_issue(
                    group.id,
                    field,
                    "meaning group name exceeds the shared 200-codepoint limit",
                ));
            }
        }
    }
    for pos in &content.pos {
        for grammar in &pos.grammar_structures {
            for variant in &grammar.variants {
                validate_rich_text_limits(&variant.content, variant.id, "content", &mut issues);
                validate_voice_profile(variant.voice_profile.as_ref(), variant.id, &mut issues);
            }
        }
        for sense in &pos.senses {
            for relation in &sense.relations {
                // 半绑定（给了目标词条没给目标词义，或反之）不满足库层
                // lexicon_relations_target_shape_check 的任何一支，此前一路放行到写入，
                // 约束错误被兜底成不透明的 500。这条必须落在两个 intent 都生效的地方：
                // 用户点「保存草稿」走的是 save，而 semantic_issues 只在 complete 时回出。
                if relation.target_word_id.is_some() != relation.target_sense_id.is_some() {
                    issues.push(meanings_issue(
                        V3ValidationIssueCode::RelationTargetShapeInvalid,
                        if relation.target_sense_id.is_none() {
                            "target_sense_id"
                        } else {
                            "target_word_id"
                        },
                        relation.id,
                        "relation target must provide both entry and meaning, or neither",
                    ));
                }
            }
            for definition in &sense.definitions {
                match definition {
                    WordDefinitionV3::ZhDefinition { id, content, .. }
                    | WordDefinitionV3::ZhSentence { id, content, .. } => {
                        validate_rich_text_limits(content, *id, "content", &mut issues);
                    }
                    WordDefinitionV3::EnDefinition { content, .. }
                    | WordDefinitionV3::EnSentence { content, .. } => {
                        validate_english_text_limits(content, &mut issues);
                    }
                }
            }
            for sentence in &sense.sentences {
                validate_english_text_limits(&sentence.en_text, &mut issues);
                for translation in &sentence.zh_translations {
                    // 译文留空是草稿的正常中间态（新建例句行默认就是空的），
                    // 只有收尾提交才要求填齐——与 validate_forms 的 complete 门一致。
                    if complete && translation.content.text().trim().is_empty() {
                        issues.push(meanings_issue(
                            V3ValidationIssueCode::SentenceTranslationRequired,
                            "content",
                            translation.id,
                            "Chinese translation content is required",
                        ));
                    }
                    let rich_text: Result<RichText, _> = serde_json::from_value(
                        serde_json::to_value(&translation.content).unwrap_or(Value::Null),
                    );
                    if rich_text
                        .as_ref()
                        .map(|content| !crate::lexicon::rich_text::is_valid(content))
                        .unwrap_or(true)
                    {
                        issues.push(meanings_issue(
                            V3ValidationIssueCode::SentenceTranslationInvalid,
                            "content",
                            translation.id,
                            "Chinese translation RichText is invalid",
                        ));
                    }
                    validate_rich_text_limits(
                        &translation.content,
                        translation.id,
                        "content",
                        &mut issues,
                    );
                }
                validate_rich_text_limits(
                    &sentence.zh_text,
                    sentence.zh_text_id,
                    "zh_text",
                    &mut issues,
                );
            }
        }
    }
    issues
}

pub(crate) fn normalize_sentence_translations(content: &mut DraftMeaningsStepContentV3) {
    for pos in &mut content.pos {
        for sense in &mut pos.senses {
            for sentence in &mut sense.sentences {
                if sentence.zh_translations.is_empty() {
                    sentence.zh_translations.push(WordSentenceTranslationV3 {
                        id: sentence.zh_text_id,
                        band: SentenceTranslationBandV3::DEFAULT,
                        content: sentence.zh_text.clone(),
                        language: Some(TranslationLanguageV3::DEFAULT),
                    });
                }
                // 历史 JSONB 与旧前端的请求都不带 language，在这里补成汉语：读路径因此恒有值，
                // 写路径落库前仓储层也拿到确定值。
                // 走 `&mut` 的 IntoIterator 而不是 `iter_mut()`：后者经 DerefMut 会把
                // `present` 翻成 true，这里不该改动 presence 语义。
                for translation in &mut sentence.zh_translations {
                    translation
                        .language
                        .get_or_insert(TranslationLanguageV3::DEFAULT);
                }
                sentence
                    .zh_translations
                    .sort_by_key(|translation| translation.band.display_order());
                // 例句难度等级与译文风格无关，别名固定按中阶、初阶、高阶的次序挑。
                let alias = [
                    SentenceTranslationBandV3::BalancedFluency,
                    SentenceTranslationBandV3::WordForWord,
                    SentenceTranslationBandV3::AdaptedCreation,
                ]
                .into_iter()
                .find_map(|band| {
                    sentence
                        .zh_translations
                        .iter()
                        .find(|translation| translation.band == band)
                });
                if let Some(alias) = alias {
                    sentence.zh_text_id = alias.id;
                    sentence.zh_text = alias.content.clone();
                }
            }
        }
    }
}

pub(crate) fn validate_complete_definition_grammar(
    content: &DraftMeaningsStepContentV3,
) -> Vec<DraftValidationIssue> {
    let mut issues = Vec::new();
    for pos in &content.pos {
        for sense in &pos.senses {
            for definition in &sense.definitions {
                let (definition_id, grammar_structure_id) = match definition {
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
                };
                if grammar_structure_id.is_some() {
                    continue;
                }
                issues.push(DraftValidationIssue {
                    step: PersistedWordStep::Meanings,
                    node_id: definition_id,
                    field: "grammar_structure_id".to_owned(),
                    code: V3ValidationIssueCode::DefinitionInvalid.as_str().to_owned(),
                    message: "请选择语法结构".to_owned(),
                    reference_location: None,
                    node_location: Some(DraftNodeLocation {
                        node_role: "meanings.definition".to_owned(),
                        pos: None,
                        pos_id: Some(pos.pos_id),
                        form_group_index: None,
                        form_group_id: None,
                        membership_id: None,
                        form_id: None,
                        variant_id: None,
                        pronunciation_id: None,
                        form_type: None,
                        dialect: None,
                        ancestor_node_ids: vec![pos.pos_id, sense.id],
                    }),
                });
            }
        }
    }
    issues
}

pub(crate) fn validate_aggregate_node_limit(
    forms: &DraftFormsStepContentV3,
    meanings: &DraftMeaningsStepContentV3,
) -> Vec<DraftValidationIssue> {
    let form_pos_ids = forms
        .pos
        .iter()
        .map(|pos| pos.pos_id)
        .collect::<HashSet<_>>();
    let shared_pos_nodes = meanings
        .pos
        .iter()
        .filter(|pos| form_pos_ids.contains(&pos.pos_id))
        .count();
    let node_count = forms_node_count(forms)
        .saturating_add(meanings_node_count(meanings))
        .saturating_sub(shared_pos_nodes);
    if node_count <= MAX_ENTRY_NODES {
        return Vec::new();
    }
    let node_id = forms
        .pos
        .first()
        .map(|pos| pos.pos_id)
        .or_else(|| meanings.pos.first().map(|pos| pos.pos_id))
        .or_else(|| meanings.sense_groups.first().map(|group| group.id))
        .unwrap_or_else(Uuid::nil);
    vec![issue(
        V3ValidationIssueCode::ContentLimitExceeded,
        "content",
        node_id,
        "entry content exceeds the shared 2000-node limit",
        location_for(node_id, None, None, None, None, None, None),
    )]
}

fn forms_node_count(content: &DraftFormsStepContentV3) -> usize {
    content
        .pos
        .iter()
        .map(|pos| {
            1 + pos.forms.len()
                + pos
                    .forms
                    .iter()
                    .map(|form| {
                        form.regional_variants
                            .variants()
                            .iter()
                            .map(|v| 1 + v.pronunciations.len() + v.component_usages.len())
                            .sum::<usize>()
                    })
                    .sum::<usize>()
                + pos.form_groups.len()
                + pos
                    .form_groups
                    .iter()
                    .map(|group| group.members.len())
                    .sum::<usize>()
        })
        .sum::<usize>()
}

fn meanings_node_count(content: &DraftMeaningsStepContentV3) -> usize {
    content.sense_groups.len()
        + content
            .pos
            .iter()
            .map(|pos| {
                1 + pos.grammar_structures.len()
                    + pos
                        .grammar_structures
                        .iter()
                        .map(|grammar| grammar.variants.len())
                        .sum::<usize>()
                    + pos.senses.len()
                    + pos
                        .senses
                        .iter()
                        .map(|sense| {
                            sense.definitions.len()
                                + sense.sentences.len()
                                + sense
                                    .sentences
                                    .iter()
                                    .map(|sentence| {
                                        sentence.links.len()
                                            + sentence.associations.len()
                                            + sentence.zh_translations.len()
                                    })
                                    .sum::<usize>()
                                + sense.relations.len()
                                + sense.component_usages.len()
                        })
                        .sum::<usize>()
            })
            .sum::<usize>()
}

pub(crate) fn validate_english_text_limits(
    content: &EnglishTextV3,
    issues: &mut Vec<DraftValidationIssue>,
) {
    for variant in english_text_variants(content) {
        validate_rich_text_limits(&variant.value, variant.id, "value", issues);
        validate_voice_profile(variant.voice_profile.as_ref(), variant.id, issues);
        if !crate::lexicon::service::grammar_form_links::valid_reading_ranges(
            variant.value.text(),
            &variant.reading_links,
        ) {
            issues.push(meanings_issue(
                V3ValidationIssueCode::DefinitionInvalid,
                "reading_links",
                variant.id,
                "invalid reading link ranges",
            ));
        }
        if !crate::lexicon::service::text_links::valid_ranges(variant) {
            issues.push(meanings_issue(
                V3ValidationIssueCode::DefinitionInvalid,
                "text_links",
                variant.id,
                "invalid text link ranges",
            ));
        }
    }
}

pub(crate) fn english_text_variants(content: &EnglishTextV3) -> Vec<&RichTextVariantV3> {
    match content {
        EnglishTextV3::Unified { common } => vec![common],
        EnglishTextV3::Distinguish { uk, us, .. } => [uk, us]
            .into_iter()
            .filter_map(|slot| match slot {
                DialectVariantRichTextSlotV3::Ready { variant } => Some(variant.as_ref()),
                DialectVariantRichTextSlotV3::Missing => None,
            })
            .collect(),
    }
}

/// 一份配置最多启用这么多个发音人；纯存储上限，与发音人清单本身无关。
const MAX_VOICE_PROFILE_VOICES: usize = 2000;
/// `speech.voices.alias` 的列约束上限。这里只卡长度不卡格式：alias 由我们自己发放，
/// 但发音人清单来自外部供应商，硬编码字符集会让以后新增的 alias 存不进来。
const MAX_VOICE_ID_CODEPOINTS: usize = 64;

/// 只做存储安全校验：数量、alias 形状、语速全局区间、重复。
///
/// **刻意不校验 alias 是否还在 `speech.voices` 里**——发音人会随供应商下线，
/// 拿存量配置去撞当下的清单只会把老词条卡成不可保存；失效由前端在界面上提示。
pub(crate) fn validate_voice_profile(
    profile: Option<&VoiceProfileV3>,
    node_id: Uuid,
    issues: &mut Vec<DraftValidationIssue>,
) {
    let Some(profile) = profile else {
        return;
    };
    let mut seen = HashSet::new();
    let mut version_ids = HashSet::new();
    let mut selected_locales = HashSet::new();
    let pool_invalid = profile.dubbing.as_ref().is_some_and(|dubbing| {
        [("gb", &dubbing.uk), ("us", &dubbing.us)]
            .into_iter()
            .any(|(accent, side)| {
                let mut sources = HashSet::new();
                side.recommendations.as_ref().is_some_and(|items| {
                    items.len() > MAX_VOICE_PROFILE_VOICES
                        || side.mode != crate::lexicon::dto::VoiceProfileModeV3::Local
                        || items.iter().any(|source| {
                            !sources.insert((source.group_id, source.recommendation_id))
                                || source.group_id.is_nil()
                                || source.recommendation_id.is_nil()
                                || source.voice_id.trim().is_empty()
                                || source.voice_id.len() > 128
                                || source.contribution_id.is_some_and(|id| {
                                    id.is_nil()
                                        || !profile.voices.iter().any(|voice| {
                                            voice.version_id == Some(id)
                                                && voice.voice_id == source.voice_id
                                                && voice.accent_group()
                                                    == Some(if accent == "gb" {
                                                        crate::speech::locale::AccentGroup::Uk
                                                    } else {
                                                        crate::speech::locale::AccentGroup::Us
                                                    })
                                        })
                                })
                        })
                })
            })
    });
    let mut pool_ids = HashSet::new();
    let voices_invalid = pool_invalid
        || profile.voices.len() > MAX_VOICE_PROFILE_VOICES
        || profile.voices.iter().any(|voice| {
            let voice_id = &voice.voice_id;
            let version_invalid = match (&voice.version_id, &voice.version_name, voice.locale) {
                (None, None, None) => profile.dubbing.is_some() || !seen.insert(voice_id.as_str()),
                (Some(id), Some(name), Some(locale)) => {
                    id.is_nil()
                        || !version_ids.insert(*id)
                        || name.trim().is_empty()
                        || name.chars().count() > 40
                        || name.contains('\0')
                        || (profile.dubbing.is_none()
                            && voice.enabled
                            && !selected_locales.insert(locale.selection_key()))
                }
                _ => true,
            };
            version_invalid
                || (profile.is_provider_pool() && !pool_ids.insert(voice_id.as_str()))
                || voice
                    .audio_asset_id
                    .is_some_and(|id| id.is_nil() || voice.version_id.is_none())
                || voice_id.trim().is_empty()
                || voice_id.chars().count() > MAX_VOICE_ID_CODEPOINTS
                || voice_id.contains('\0')
                || !(MIN_SPEECH_RATE_PERCENT..=MAX_SPEECH_RATE_PERCENT)
                    .contains(&voice.rate_percent)
                || voice
                    .pitch_semitones
                    .is_some_and(|pitch| !(-12..=12).contains(&pitch))
                || voice
                    .volume_percent
                    .is_some_and(|volume| !(0..=100).contains(&volume))
                || voice.style.as_ref().is_some_and(|style| {
                    style.trim().is_empty() || style.chars().count() > 64 || style.contains('\0')
                })
                || voice.style_degree.as_ref().is_some_and(|degree| {
                    degree
                        .as_f64()
                        .is_none_or(|degree| !(0.01..=2.0).contains(&degree))
                })
                || voice.role.as_ref().is_some_and(|role| {
                    role.trim().is_empty() || role.chars().count() > 64 || role.contains('\0')
                })
        });
    if voices_invalid {
        issues.push(meanings_issue(
            V3ValidationIssueCode::VoiceProfileInvalid,
            "voice_profile",
            node_id,
            "voice profile must list at most 2000 distinct non-empty voice ids, each with a rate within -50..=100",
        ));
    }
}

fn validate_rich_text_limits(
    content: &RichTextV3,
    node_id: Uuid,
    field: &str,
    issues: &mut Vec<DraftValidationIssue>,
) {
    if content.text().chars().count() > MAX_RICH_TEXT_CODEPOINTS {
        issues.push(meanings_limit_issue(
            node_id,
            field,
            "rich text exceeds the shared 5000-codepoint limit",
        ));
    }
    if content.decoration_count() > MAX_ENTRY_NODES {
        issues.push(meanings_limit_issue(
            node_id,
            field,
            "rich text decorations exceed the shared 2000-node limit",
        ));
    }
}

fn meanings_limit_issue(node_id: Uuid, field: &str, message: &str) -> DraftValidationIssue {
    meanings_issue(
        V3ValidationIssueCode::ContentLimitExceeded,
        field,
        node_id,
        message,
    )
}

pub(crate) fn meanings_issue(
    code: V3ValidationIssueCode,
    field: &str,
    node_id: Uuid,
    message: &str,
) -> DraftValidationIssue {
    DraftValidationIssue {
        step: PersistedWordStep::Meanings,
        node_id,
        field: field.to_owned(),
        code: code.as_str().to_owned(),
        message: message.to_owned(),
        reference_location: None,
        node_location: Some(DraftNodeLocation {
            node_role: "meanings".to_owned(),
            pos: None,
            pos_id: None,
            form_group_index: None,
            form_group_id: None,
            membership_id: None,
            form_id: None,
            variant_id: None,
            pronunciation_id: None,
            form_type: None,
            dialect: None,
            ancestor_node_ids: Vec::new(),
        }),
    }
}

fn validate_form_content(
    form: &WordConcreteFormV3,
    pos_id: Uuid,
    complete: bool,
    node_roles: &mut HashMap<Uuid, &'static str>,
    issues: &mut Vec<DraftValidationIssue>,
) {
    for v in form.regional_variants.variants() {
        validate_variant(
            form.id,
            pos_id,
            v.id,
            v.dialect,
            v.spelling,
            v.spelling_rich.as_ref(),
            v.spelling_speech.as_deref(),
            v.pronunciations,
            complete,
            node_roles,
            issues,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn validate_variant(
    form_id: Uuid,
    pos_id: Uuid,
    variant_id: Uuid,
    dialect: Dialect,
    spelling: &str,
    spelling_rich: Option<&RichTextV2V3>,
    spelling_speech: Option<&crate::lexicon::dto::SpellingSpeechV3>,
    pronunciations: &[crate::lexicon::dto::WordPronunciationV3],
    complete: bool,
    node_roles: &mut HashMap<Uuid, &'static str>,
    issues: &mut Vec<DraftValidationIssue>,
) {
    let variant_location = location_for(
        variant_id,
        Some(pos_id),
        None,
        None,
        Some(form_id),
        Some((variant_id, dialect)),
        None,
    );
    register_node(
        node_roles,
        variant_id,
        "forms.form_variant",
        issues,
        variant_location.clone(),
    );
    if complete && spelling.trim().is_empty() {
        issues.push(issue(
            V3ValidationIssueCode::VariantSpellingRequired,
            "spelling",
            variant_id,
            "a complete regional variant requires spelling",
            variant_location.clone(),
        ));
    }
    if spelling.chars().count() > MAX_HEADWORD_CODEPOINTS {
        issues.push(issue(
            V3ValidationIssueCode::ContentLimitExceeded,
            "spelling",
            variant_id,
            "variant spelling exceeds the shared 200-codepoint limit",
            variant_location.clone(),
        ));
    }
    if let Some(speech) = spelling_speech {
        let valid = speech.clone().contents_mut().all(|content| {
            content.text == spelling
                && crate::lexicon::rich_text::canonicalize_spelling_speech(content)
        });
        if !valid {
            issues.push(issue(
                V3ValidationIssueCode::SpellingRichTextInvalid,
                "spelling_speech",
                variant_id,
                "spelling speech must match spelling and contain only valid pauses",
                variant_location.clone(),
            ));
        }
        let start = issues.len();
        validate_voice_profile(Some(&speech.voice_profile), variant_id, issues);
        for issue in &mut issues[start..] {
            issue.field = "spelling_speech".to_owned();
            issue.step = PersistedWordStep::Forms;
            issue.node_location = Some(variant_location.clone());
        }
    }
    if let Some(rich) = spelling_rich
        && (rich.text != spelling
            || !crate::lexicon::rich_text::canonicalize_spelling(&mut rich.clone()))
    {
        issues.push(issue(
            V3ValidationIssueCode::SpellingRichTextInvalid,
            "spelling_rich",
            variant_id,
            "spelling rich text must match the normalized spelling and contain only valid italic or liaison annotations",
            variant_location.clone(),
        ));
    }
    if complete && pronunciations.is_empty() {
        issues.push(issue(
            V3ValidationIssueCode::PronunciationRequired,
            "pronunciations",
            variant_id,
            "a complete regional variant requires at least one pronunciation",
            variant_location,
        ));
    }
    for pronunciation in pronunciations {
        let pronunciation_location = location_for(
            pronunciation.id,
            Some(pos_id),
            None,
            None,
            Some(form_id),
            Some((variant_id, dialect)),
            Some(pronunciation.id),
        );
        register_node(
            node_roles,
            pronunciation.id,
            "forms.pronunciation",
            issues,
            pronunciation_location.clone(),
        );
        for (field, value) in [
            ("dict_phonetic", pronunciation.dict_phonetic.as_str()),
            ("actual_pron", pronunciation.actual_pron.as_str()),
        ] {
            if value.chars().count() > MAX_HEADWORD_CODEPOINTS {
                issues.push(issue(
                    V3ValidationIssueCode::ContentLimitExceeded,
                    field,
                    pronunciation.id,
                    "pronunciation field exceeds the shared 200-codepoint limit",
                    pronunciation_location.clone(),
                ));
            }
        }
        for (field, plain, rich) in [
            (
                "dict_phonetic",
                pronunciation.dict_phonetic.as_str(),
                pronunciation.dict_phonetic_rich.as_ref(),
            ),
            (
                "actual_pron",
                pronunciation.actual_pron.as_str(),
                pronunciation.actual_pron_rich.as_ref(),
            ),
        ] {
            let Some(rich) = rich else { continue };
            let valid = serde_json::to_value(rich)
                .ok()
                .and_then(|value| serde_json::from_value::<RichText>(value).ok())
                .is_some_and(|value| crate::lexicon::rich_text::is_valid(&value));
            if rich.text() != plain || !valid {
                issues.push(issue(
                    V3ValidationIssueCode::PhoneticRichTextInvalid,
                    field,
                    pronunciation.id,
                    "phonetic rich text must match the plain field and contain valid annotations",
                    pronunciation_location.clone(),
                ));
            }
        }
        if let Some(synthesis) = &pronunciation.synthesis {
            use crate::lexicon::dto::PhonemeLocaleV3;
            for (side, candidate) in [("uk", &synthesis.uk), ("us", &synthesis.us)] {
                let Some(candidate) = candidate else { continue };
                if candidate.source
                    == Some(crate::lexicon::dto::PronunciationSpeechSourceV3::Upload)
                    && !{
                        let locale = if side == "uk" { "en-GB" } else { "en-US" };
                        let choice = pronunciation.audio_assets.iter().any(|asset| {
                            asset.locale.as_str() == locale && asset.is_default.is_some()
                        });
                        pronunciation.audio_assets.iter().any(|asset| {
                            asset.locale.as_str() == locale
                                && (!choice || asset.is_default == Some(true))
                        })
                    }
                {
                    issues.push(issue(
                        V3ValidationIssueCode::PhoneticRichTextInvalid,
                        &format!("synthesis.{side}.source"),
                        pronunciation.id,
                        "uploaded source requires a recording for this accent",
                        pronunciation_location.clone(),
                    ));
                }
                if let Some(speech) = &candidate.spelling_speech {
                    let field = format!("synthesis.{side}.spelling_speech");
                    let accent = if side == "uk" {
                        crate::speech::locale::AccentGroup::Uk
                    } else {
                        crate::speech::locale::AccentGroup::Us
                    };
                    if candidate.source.is_none()
                        || speech.content_by_accent.is_some()
                        || speech.content.text != spelling
                        || !crate::lexicon::rich_text::canonicalize_spelling_speech(
                            &mut speech.content.clone(),
                        )
                        || speech
                            .audio_assets
                            .iter()
                            .any(|asset| asset.locale.accent_group() != accent)
                        || speech
                            .voice_profile
                            .voices
                            .iter()
                            .any(|voice| voice.accent_group().is_some_and(|owner| owner != accent))
                    {
                        issues.push(issue(
                            V3ValidationIssueCode::SpellingRichTextInvalid,
                            &field,
                            pronunciation.id,
                            "reading spelling speech must match the spelling, source and accent",
                            pronunciation_location.clone(),
                        ));
                    }
                    let offset = issues.len();
                    validate_voice_profile(Some(&speech.voice_profile), pronunciation.id, issues);
                    for issue in &mut issues[offset..] {
                        issue.field.clone_from(&field);
                        issue.step = PersistedWordStep::Forms;
                        issue.node_location = Some(pronunciation_location.clone());
                    }
                }
                for (alphabet, speech) in [
                    ("ipa", &candidate.ipa_speech),
                    ("ups", &candidate.ups_speech),
                ] {
                    let Some(speech) = speech else { continue };
                    let field = format!("synthesis.{side}.{alphabet}_speech");
                    let chars: Vec<_> = spelling.chars().collect();
                    let valid_gaps = speech.content.annotations.iter().all(|mark| {
                        let crate::lexicon::dto::RichTextAnnotationV3::Pause { at, .. } = mark
                        else {
                            return matches!(
                                mark,
                                crate::lexicon::dto::RichTextAnnotationV3::SayAs { .. }
                                    | crate::lexicon::dto::RichTextAnnotationV3::Sub { .. }
                            );
                        };
                        let at = *at;
                        at > 0
                            && at < chars.len()
                            && (chars[at - 1].is_whitespace() || chars[at].is_whitespace())
                            && chars[..at].iter().any(|c| !c.is_whitespace())
                            && chars[at..].iter().any(|c| !c.is_whitespace())
                    });
                    if speech.content.text != spelling
                        || !valid_gaps
                        || !crate::lexicon::rich_text::canonicalize_spelling_speech(
                            &mut speech.content.clone(),
                        )
                    {
                        issues.push(issue(V3ValidationIssueCode::PhoneticRichTextInvalid, &field,
                            pronunciation.id, "synthesis settings must match spelling and contain only valid word-boundary pauses", pronunciation_location.clone()));
                    }
                    let offset = issues.len();
                    validate_voice_profile(Some(&speech.voice_profile), pronunciation.id, issues);
                    for issue in &mut issues[offset..] {
                        issue.field.clone_from(&field);
                        issue.step = PersistedWordStep::Forms;
                        issue.node_location = Some(pronunciation_location.clone());
                    }
                }
            }
            let dual = synthesis.uk.is_some() || synthesis.us.is_some();
            let uk = synthesis.for_locale(PhonemeLocaleV3::EnGb, dialect);
            let us = synthesis.for_locale(PhonemeLocaleV3::EnUs, dialect);
            let mut candidates = vec![("synthesis", synthesis, complete && !dual, dialect)];
            if dual {
                candidates.extend([
                    (
                        "synthesis.uk",
                        &uk,
                        complete
                            && matches!(dialect, Dialect::Common | Dialect::Uk)
                            && !matches!(
                                synthesis.source_for(PhonemeLocaleV3::EnGb),
                                Some(
                                    crate::lexicon::dto::PronunciationSpeechSourceV3::None
                                        | crate::lexicon::dto::PronunciationSpeechSourceV3::Upload
                                )
                            ),
                        Dialect::Uk,
                    ),
                    (
                        "synthesis.us",
                        &us,
                        complete
                            && matches!(dialect, Dialect::Common | Dialect::Us)
                            && !matches!(
                                synthesis.source_for(PhonemeLocaleV3::EnUs),
                                Some(
                                    crate::lexicon::dto::PronunciationSpeechSourceV3::None
                                        | crate::lexicon::dto::PronunciationSpeechSourceV3::Upload
                                )
                            ),
                        Dialect::Us,
                    ),
                ]);
            }
            for (prefix, synthesis, complete, dialect) in candidates {
                let recorded = |accent| {
                    let explicit = pronunciation
                        .synthesis
                        .as_ref()
                        .is_some_and(|s| match accent {
                            crate::speech::locale::AccentGroup::Uk => {
                                s.source_for(PhonemeLocaleV3::EnGb).is_some()
                            }
                            crate::speech::locale::AccentGroup::Us => {
                                s.source_for(PhonemeLocaleV3::EnUs).is_some()
                            }
                            _ => false,
                        });
                    !explicit
                        && pronunciation.audio_assets.iter().any(|asset| {
                            asset.is_default == Some(true) && asset.locale.accent_group() == accent
                        })
                };
                use crate::speech::locale::AccentGroup;
                let complete = complete
                    && !match dialect {
                        Dialect::Uk => recorded(AccentGroup::Uk),
                        Dialect::Us => recorded(AccentGroup::Us),
                        Dialect::Common => recorded(AccentGroup::Uk) && recorded(AccentGroup::Us),
                    };
                let issue_offset = issues.len();
                for (field, value, limit) in [
                    (
                        "synthesis.ipa",
                        &synthesis.ipa,
                        crate::lexicon::rich_text::MAX_PHONEME_CODEPOINTS,
                    ),
                    (
                        "synthesis.ups",
                        &synthesis.ups,
                        crate::lexicon::rich_text::MAX_UPS_CODEPOINTS,
                    ),
                ] {
                    if value.chars().count() > limit || value.chars().any(char::is_control) {
                        issues.push(issue(
                        V3ValidationIssueCode::ContentLimitExceeded,
                        field,
                        pronunciation.id,
                        "synthesis input exceeds its length limit or contains control characters",
                        pronunciation_location.clone(),
                    ));
                    }
                }
                if let Some(words) = &synthesis.ups_words
                    && (words.is_empty()
                        || words.len() > 30
                        || words.iter().any(|word| {
                            word.text.trim().is_empty()
                                || word.text.chars().count() > 200
                                || word.text.chars().any(char::is_control)
                                || word.phoneme.trim().is_empty()
                                || word.phoneme.len() > 1600
                                || !word.phoneme.is_ascii()
                                || word.phoneme.chars().any(char::is_control)
                        }))
                {
                    issues.push(issue(
                        V3ValidationIssueCode::ContentLimitExceeded,
                        "synthesis.ups",
                        pronunciation.id,
                        "UPS word metadata must contain 1-30 bounded, nonempty text/phoneme pairs",
                        pronunciation_location.clone(),
                    ));
                }
                if complete && synthesis.use_spelling != Some(true) {
                    use crate::lexicon::dto::PhonemeLocaleV3;
                    let candidate_locale = match synthesis.alphabet {
                        RichTextPhonemeAlphabet::Ipa => synthesis.ipa_locale,
                        RichTextPhonemeAlphabet::Ups => synthesis.ups_locale,
                    };
                    let mismatch = matches!(
                        (dialect, candidate_locale),
                        (Dialect::Uk, Some(PhonemeLocaleV3::EnUs))
                            | (Dialect::Us, Some(PhonemeLocaleV3::EnGb))
                    );
                    let selected_phoneme = match synthesis.alphabet {
                        RichTextPhonemeAlphabet::Ipa => &synthesis.ipa,
                        RichTextPhonemeAlphabet::Ups => &synthesis.ups,
                    };
                    let unconfirmed_common = dialect == Dialect::Common
                        && candidate_locale.is_none()
                        && (synthesis.use_spelling == Some(false)
                            || !selected_phoneme.trim().is_empty());
                    if dialect == Dialect::Common && !dual {
                        for (field, text, locale) in [
                            ("synthesis.ipa", &synthesis.ipa, synthesis.ipa_locale),
                            ("synthesis.ups", &synthesis.ups, synthesis.ups_locale),
                        ] {
                            let selected_field = match synthesis.alphabet {
                                RichTextPhonemeAlphabet::Ipa => "synthesis.ipa",
                                RichTextPhonemeAlphabet::Ups => "synthesis.ups",
                            };
                            if field != selected_field
                                && !text.trim().is_empty()
                                && locale.is_none()
                            {
                                issues.push(issue(
                                    V3ValidationIssueCode::PronunciationRequired,
                                    field,
                                    pronunciation.id,
                                    "phoneme accent must be confirmed before publication",
                                    pronunciation_location.clone(),
                                ));
                            }
                        }
                    }
                    if mismatch || unconfirmed_common {
                        let field = if synthesis.alphabet == RichTextPhonemeAlphabet::Ipa {
                            "synthesis.ipa"
                        } else {
                            "synthesis.ups"
                        };
                        issues.push(issue(
                        V3ValidationIssueCode::PronunciationRequired,
                        field,
                        pronunciation.id,
                        "selected phoneme accent must be confirmed and match the regional variant",
                        pronunciation_location.clone(),
                    ));
                    }
                }
                // Only legacy candidates without word metadata retain whole-phrase behavior.
                if complete
                    && synthesis.use_spelling != Some(true)
                    && synthesis.alphabet == RichTextPhonemeAlphabet::Ups
                {
                    let text_words: Vec<_> = spelling.split_whitespace().collect();
                    if (synthesis.ups_words.is_some()
                        || (synthesis.use_spelling == Some(false) && text_words.len() > 1))
                        && !synthesis.ups_words.as_ref().is_some_and(|words| {
                            words.len() == text_words.len()
                                && words
                                    .iter()
                                    .zip(&text_words)
                                    .all(|(word, text)| word.text == *text)
                                && words
                                    .iter()
                                    .map(|word| word.phoneme.as_str())
                                    .collect::<Vec<_>>()
                                    .join(" ")
                                    == synthesis.ups.trim()
                        })
                    {
                        issues.push(issue(V3ValidationIssueCode::PronunciationRequired, "synthesis.ups", pronunciation.id,
                        "UPS phrase word boundaries are missing or stale; convert again from actual pronunciation", pronunciation_location.clone()));
                    }
                }
                let (field, selected) = match synthesis.alphabet {
                    RichTextPhonemeAlphabet::Ipa => ("synthesis.ipa", &synthesis.ipa),
                    RichTextPhonemeAlphabet::Ups => ("synthesis.ups", &synthesis.ups),
                };
                if complete
                    && synthesis.use_spelling != Some(true)
                    && (prefix != "synthesis"
                        || synthesis.use_spelling == Some(false)
                        || !synthesis.ipa.trim().is_empty()
                        || !synthesis.ups.trim().is_empty())
                    && (selected.trim().is_empty()
                        || (synthesis.alphabet == RichTextPhonemeAlphabet::Ups
                            && !selected.is_ascii()))
                {
                    issues.push(issue(
                        V3ValidationIssueCode::PronunciationRequired,
                        field,
                        pronunciation.id,
                        "configured synthesis requires the selected phoneme input",
                        pronunciation_location.clone(),
                    ));
                }
                for problem in &mut issues[issue_offset..] {
                    problem.field = problem.field.replacen("synthesis", prefix, 1);
                }
            }
        }
        let mut profile_issues = Vec::new();
        validate_voice_profile(
            pronunciation.voice_profile.as_ref(),
            pronunciation.id,
            &mut profile_issues,
        );
        for mut problem in profile_issues {
            problem.step = PersistedWordStep::Forms;
            problem.field = "dict_phonetic".into();
            problem.node_location = Some(pronunciation_location.clone());
            issues.push(problem);
        }
        let complete_row = !pronunciation.dict_phonetic.trim().is_empty()
            && !pronunciation.actual_pron.trim().is_empty()
            && pronunciation.style.is_some();
        if complete && !complete_row {
            issues.push(issue(
                V3ValidationIssueCode::PronunciationRequired,
                if pronunciation.dict_phonetic.trim().is_empty() {
                    "dict_phonetic"
                } else if pronunciation.actual_pron.trim().is_empty() {
                    "actual_pron"
                } else {
                    "style"
                },
                pronunciation.id,
                "a complete pronunciation requires all fields",
                pronunciation_location,
            ));
        }
    }
}

pub(crate) fn v3_issue(issue: &DraftValidationIssue) -> V3DraftValidationIssue {
    let location = issue.node_location.as_ref();
    V3DraftValidationIssue {
        schema_version: 3,
        step: issue.step,
        node_id: issue.node_id,
        field: issue.field.clone(),
        code: V3ValidationIssueCode::from_wire(&issue.code)
            .expect("V3 contract validators only emit the closed V3 issue catalog"),
        message: issue.message.clone(),
        node_location: V3DraftNodeLocation {
            content_id: None,
            content_slot_id: None,
            node_role: location
                .map_or_else(|| "entry".to_owned(), |location| location.node_role.clone()),
            ancestor_node_ids: location
                .map_or_else(Vec::new, |location| location.ancestor_node_ids.clone()),
            pos_id: location.and_then(|location| location.pos_id),
            form_group_id: location.and_then(|location| location.form_group_id),
            membership_id: location.and_then(|location| location.membership_id),
            form_id: location.and_then(|location| location.form_id),
            variant_id: location.and_then(|location| location.variant_id),
            pronunciation_id: location.and_then(|location| location.pronunciation_id),
            form_type: location.and_then(|location| location.form_type.clone()),
            dialect: location.and_then(|location| location.dialect),
        },
    }
}

pub(crate) fn v3_issues(issues: &[DraftValidationIssue]) -> Vec<V3DraftValidationIssue> {
    issues.iter().map(v3_issue).collect()
}

pub(crate) fn normalize_pronunciation_text(value: &str) -> String {
    value.nfkc().collect::<String>().trim().to_lowercase()
}

fn register_node(
    roles: &mut HashMap<Uuid, &'static str>,
    id: Uuid,
    role: &'static str,
    issues: &mut Vec<DraftValidationIssue>,
    location: DraftNodeLocation,
) {
    if let Some(previous) = roles.insert(id, role) {
        issues.push(issue(
            V3ValidationIssueCode::DuplicateNodeId,
            "id",
            id,
            if previous == role {
                "the same stable UUID appears more than once"
            } else {
                "the same stable UUID is used for different node roles"
            },
            location,
        ));
    }
}

fn issue(
    code: V3ValidationIssueCode,
    field: &str,
    node_id: Uuid,
    message: &str,
    location: DraftNodeLocation,
) -> DraftValidationIssue {
    DraftValidationIssue {
        step: PersistedWordStep::Forms,
        node_id,
        field: field.to_owned(),
        code: code.as_str().to_owned(),
        message: message.to_owned(),
        reference_location: None,
        node_location: Some(location),
    }
}

#[allow(clippy::too_many_arguments)]
fn location_for(
    node_id: Uuid,
    pos_id: Option<Uuid>,
    form_group_id: Option<Uuid>,
    membership_id: Option<Uuid>,
    form_id: Option<Uuid>,
    variant: Option<(Uuid, Dialect)>,
    pronunciation_id: Option<Uuid>,
) -> DraftNodeLocation {
    let mut ancestors = [pos_id, form_group_id, form_id, variant.map(|item| item.0)]
        .into_iter()
        .flatten()
        .filter(|id| *id != node_id)
        .collect::<Vec<_>>();
    ancestors.dedup();
    DraftNodeLocation {
        node_role: if pronunciation_id.is_some() {
            "forms.pronunciation"
        } else if variant.is_some() {
            "forms.form_variant"
        } else if membership_id.is_some() {
            "forms.group_membership"
        } else if form_id.is_some() {
            "forms.concrete_form"
        } else if form_group_id.is_some() {
            "forms.form_group"
        } else {
            "forms.pos"
        }
        .to_owned(),
        pos: None,
        pos_id,
        form_group_index: None,
        form_group_id,
        membership_id,
        form_id,
        variant_id: variant.map(|item| item.0),
        pronunciation_id,
        form_type: None,
        dialect: variant.map(|item| item.1),
        ancestor_node_ids: ancestors,
    }
}

fn raw_forms_issues(value: &Value) -> Vec<DraftValidationIssue> {
    let mut issues = Vec::new();
    collect_forbidden_fields(
        value,
        &[
            "base_form",
            "parent_form_id",
            "derived_from_form_id",
            "sort_order",
            "headwords",
            "presentation",
            "compatibility",
        ],
        &mut issues,
        None,
    );
    if value
        .get("content")
        .and_then(|content| content.get("forms_format"))
        .is_some()
    {
        return issues;
    }
    let Some(pos_items) = value
        .get("content")
        .and_then(|content| content.get("pos"))
        .and_then(Value::as_array)
    else {
        return issues;
    };
    for pos in pos_items {
        let pos_id = uuid_field(pos, "pos_id");
        for group in pos
            .get("form_groups")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if !valid_raw_dialect_rules(group.get("dialect_rules")) {
                let group_id = uuid_field(group, "id");
                let group_node_id = group_id.unwrap_or_else(Uuid::nil);
                issues.push(issue(
                    V3ValidationIssueCode::DialectRulesInvalid,
                    "dialect_rules",
                    group_node_id,
                    "dialect_rules must be one of unified/unified, unified/distinguish, or distinguish/distinguish",
                    location_for(group_node_id, pos_id, group_id, None, None, None, None),
                ));
            }
        }
        let Some(forms) = pos.get("forms").and_then(Value::as_array) else {
            continue;
        };
        for form in forms {
            let form_id = uuid_field(form, "id").unwrap_or_else(Uuid::nil);
            if let Some(form_type) = form.get("form_type").and_then(Value::as_str)
                && !is_known_form_type(form_type)
            {
                issues.push(issue(
                    V3ValidationIssueCode::InvalidFormTypeForPartOfSpeech,
                    "form_type",
                    form_id,
                    "form_type must be a valid catalog code",
                    location_for(form_id, pos_id, None, None, Some(form_id), None, None),
                ));
            }
            let regional = form.get("regional_variants");
            if !valid_regional_shape(regional) {
                issues.push(issue(
                    V3ValidationIssueCode::InvalidRegionalVariantShape,
                    "regional_variants",
                    form_id,
                    "regional_variants must be common xor complete uk_us",
                    location_for(form_id, pos_id, None, None, Some(form_id), None, None),
                ));
            }
        }
    }
    issues
}

fn valid_raw_dialect_rules(value: Option<&Value>) -> bool {
    let Some(object) = value.and_then(Value::as_object) else {
        return false;
    };
    if object.len() != 2 {
        return false;
    }
    let spelling = object.get("spelling_mode").and_then(Value::as_str);
    let phonetic = object.get("phonetic_mode").and_then(Value::as_str);
    (spelling == Some("unified") && matches!(phonetic, Some("unified") | Some("distinguish")))
        || (spelling == Some("distinguish") && phonetic == Some("distinguish"))
}

fn valid_regional_shape(value: Option<&Value>) -> bool {
    let Some(object) = value.and_then(Value::as_object) else {
        return false;
    };
    match object.get("mode").and_then(Value::as_str) {
        Some("common") => {
            object.get("common").is_some_and(|variant| {
                variant.get("dialect").and_then(Value::as_str) == Some("common")
            }) && !object.contains_key("uk")
                && !object.contains_key("us")
        }
        Some("uk_us_many") => {
            ["uk", "us"].iter().all(|side| {
                object
                    .get(*side)
                    .and_then(Value::as_array)
                    .is_some_and(|rows| {
                        !rows.is_empty()
                            && rows.len() <= 2000
                            && rows.iter().all(|row| {
                                row.get("dialect").and_then(Value::as_str) == Some(*side)
                            })
                    })
            }) && !object.contains_key("common")
        }
        Some("uk_us") => {
            object
                .get("uk")
                .is_some_and(|variant| variant.get("dialect").and_then(Value::as_str) == Some("uk"))
                && object.get("us").is_some_and(|variant| {
                    variant.get("dialect").and_then(Value::as_str) == Some("us")
                })
                && !object.contains_key("common")
        }
        _ => false,
    }
}

fn is_known_form_type(value: &str) -> bool {
    crate::lexicon::form_types::valid_code(value)
}

fn collect_forbidden_fields(
    value: &Value,
    forbidden: &[&str],
    issues: &mut Vec<DraftValidationIssue>,
    context: Option<Uuid>,
) {
    match value {
        Value::Object(object) => collect_forbidden_object(object, forbidden, issues, context),
        Value::Array(items) => {
            for item in items {
                collect_forbidden_fields(item, forbidden, issues, context);
            }
        }
        _ => {}
    }
}

fn collect_forbidden_object(
    object: &Map<String, Value>,
    forbidden: &[&str],
    issues: &mut Vec<DraftValidationIssue>,
    context: Option<Uuid>,
) {
    let node_id = object
        .get("id")
        .and_then(Value::as_str)
        .and_then(|value| Uuid::parse_str(value).ok())
        .or(context);
    for (field, nested) in object {
        if forbidden.contains(&field.as_str()) {
            let node_id = node_id.unwrap_or_else(Uuid::nil);
            issues.push(issue(
                V3ValidationIssueCode::ForbiddenV3Field,
                field,
                node_id,
                "field is not part of the V3 writable contract",
                location_for(node_id, None, None, None, None, None, None),
            ));
        }
        // 成分用词自带 target_headword / target_gloss 目标快照，与关联词那两个
        // 「响应专属」同名字段无关，不能被禁用字段扫描误伤。成分本身是
        // deny_unknown_fields 的闭合 union，多余键交给 serde 拒。
        // 注意本函数由 forms 与 meanings 两条解码路径共用：forms 的禁用名单里没有一项
        // 会出现在成分对象内，所以那侧不受影响，只是错误形状从结构化 issue 退成通用 422。
        // 配音来源的 group_id 属于 voice_profile 的闭合 DTO，不是旧词形分组字段。
        // 未知键仍由 VoiceProfileV3 及其嵌套 deny_unknown_fields 拒绝。
        if matches!(field.as_str(), "component_usages" | "voice_profile") {
            continue;
        }
        collect_forbidden_fields(nested, forbidden, issues, node_id);
    }
}

fn uuid_field(value: &Value, field: &str) -> Option<Uuid> {
    value
        .get(field)
        .and_then(Value::as_str)
        .and_then(|value| Uuid::parse_str(value).ok())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::lexicon::dto::{PhraseComponentUsageV3, SaveFormsStepInputV3};

    // C1 selection from the approved matrix:
    // V3-U01/02/03/04/06/06a/06b/06c/07/07b/08/10b/11a/11b/11c.
    // Database migration and successful V3 persistence remain C2 and are not simulated here.
    #[test]
    fn spelling_rich_contract_preserves_valid_decorations_and_rejects_invalid_values() {
        let path = "/content/pos/0/forms/0/regional_variants/common";
        let rich = json!({"version":2,"text":"colour","annotations":[
            {"type":"italic","start":0,"end":3},
            {"type":"liaison","start":1,"end":5,"start_len":2}
        ]});
        let mut raw = valid_request();
        raw.pointer_mut(path).unwrap()["spelling_rich"] = rich.clone();
        let input = decode_valid(raw.clone());
        assert!(validate_forms(&input.content, StepSaveIntent::Save).is_empty());
        assert_eq!(
            serde_json::to_value(&input).unwrap().pointer(path).unwrap()["spelling_rich"],
            rich
        );
        for invalid in [
            json!(null),
            json!({"version":1,"text":"colour","spans":[],"liaisons":[]}),
        ] {
            raw.pointer_mut(path).unwrap()["spelling_rich"] = invalid;
            assert!(decode_v3_forms_request::<SaveFormsStepInputV3>(raw.clone()).is_err());
        }
        for invalid in [
            json!({"version":2,"text":"color","annotations":[]}),
            json!({"version":2,"text":"colour","annotations":[{"type":"italic","start":0,"end":7}]}),
            json!({"version":2,"text":"colour","annotations":[{"type":"liaison","start":0,"end":2,"start_len":3}]}),
            json!({"version":2,"text":"colour","annotations":[{"type":"pause","at":0,"duration_ms":500}]}),
            json!({"version":2,"text":"colour","annotations":[{"type":"emphasis","start":0,"end":3,"level":"core"}]}),
        ] {
            raw.pointer_mut(path).unwrap()["spelling_rich"] = invalid;
            let input = decode_valid(raw.clone());
            let issues = validate_forms(&input.content, StepSaveIntent::Save);
            assert!(
                issues
                    .iter()
                    .any(|issue| issue.code == "spelling_rich_text_invalid"
                        && issue.field == "spelling_rich"
                        && issue.node_id.to_string() == "019d2a80-0000-7000-8000-000000000003")
            );
        }
    }

    #[test]
    fn phoneme_speech_is_independent_and_validates_pauses_and_profiles() {
        let path = "/content/pos/0/forms/0/regional_variants/common";
        let mut raw = valid_request();
        raw.pointer_mut(path).unwrap()["spelling"] = json!("hello there");
        let speech = |duration| json!({"content":{"version":2,"text":"hello there","annotations":[{"type":"pause","at":5,"duration_ms":duration}]},"voice_profile":{"voices":[{"voice_id":"sonia","enabled":true,"rate_percent":10}]}});
        raw.pointer_mut(path).unwrap()["pronunciations"][0]["synthesis"] = json!({"alphabet":"ipa","ipa":"","ups":"","uk":{"ipa":"həˈləʊ ðeə","ups":"H AX L O DH EH","ipa_speech":speech(500),"ups_speech":speech(1000)},"us":{"ipa":"həˈloʊ ðɛɹ","ups":"H AX L O DH EH R","ipa_speech":speech(1500),"ups_speech":speech(2000)}});
        raw.pointer_mut(path).unwrap()["component_usages"] = json!([]);
        let input = decode_valid(raw.clone());
        assert!(validate_forms(&input.content, StepSaveIntent::Save).is_empty());
        assert_eq!(serde_json::to_value(input).unwrap(), raw);
        let speech_path = format!("{path}/pronunciations/0/synthesis/uk/ipa_speech");
        for (pointer, value) in [
            ("/content/text", json!("wrong")),
            ("/content/annotations/0/at", json!(2)),
            ("/content/annotations/0/duration_ms", json!(5001)),
            (
                "/content/annotations",
                json!([{"type":"liaison","start":0,"end":7}]),
            ),
            ("/voice_profile/voices/0/rate_percent", json!(101)),
        ] {
            let mut invalid = raw.clone();
            *invalid
                .pointer_mut(&speech_path)
                .unwrap()
                .pointer_mut(pointer)
                .unwrap() = value;
            let issues = validate_forms(&decode_valid(invalid).content, StepSaveIntent::Save);
            assert!(
                issues
                    .iter()
                    .any(|issue| issue.field == "synthesis.uk.ipa_speech")
            );
        }
        *raw.pointer_mut(&speech_path).unwrap() = Value::Null;
        assert!(decode_v3_forms_request::<SaveFormsStepInputV3>(raw).is_err());
    }

    #[test]
    fn spelling_speech_equality_compares_settings_and_pauses_semantically() {
        fn shared_audio_equal(
            left: Option<&crate::lexicon::dto::SpellingSpeechV3>,
            right: Option<&crate::lexicon::dto::SpellingSpeechV3>,
        ) -> bool {
            spelling_speech_equal(left, right, SpellingAudioOwner::Shared)
        }
        let speech = |voices| {
            serde_json::from_value::<crate::lexicon::dto::SpellingSpeechV3>(json!({"content":{"version":2,"text":"hello there","annotations":[]},"voice_profile":{"voices":voices}})).unwrap()
        };
        let empty = speech(json!([]));
        assert!(shared_audio_equal(None, Some(&empty)));
        let overrides = |annotations| {
            let mut value = serde_json::to_value(&empty).unwrap();
            value["content"]["text"] = json!("hello there friend");
            value["content_by_accent"] = json!({
                "uk": {"version":2,"text":"hello there friend","annotations":annotations}
            });
            serde_json::from_value::<crate::lexicon::dto::SpellingSpeechV3>(value).unwrap()
        };
        let first = json!({"type":"pause","at":5,"duration_ms":10});
        let second = json!({"type":"pause","at":11,"duration_ms":500});
        assert!(shared_audio_equal(
            Some(&overrides(json!([first, second]))),
            Some(&overrides(json!([second, first])))
        ));
        assert!(!shared_audio_equal(
            Some(&overrides(json!([]))),
            Some(&empty)
        ));

        let sonia = json!({"voice_id":"sonia","enabled":true,"rate_percent":0});
        let guy = json!({"voice_id":"guy","enabled":false,"rate_percent":10});
        let left = speech(json!([sonia, guy]));
        let right = speech(json!([guy, sonia]));
        assert!(shared_audio_equal(Some(&left), Some(&right)));
        let explicit = |speech: &crate::lexicon::dto::SpellingSpeechV3| {
            let mut value = serde_json::to_value(speech).unwrap();
            value["voice_profile"]["dubbing"] =
                json!({"area":"word","uk":{"mode":"local"},"us":{"mode":"local"}});
            serde_json::from_value(value).unwrap()
        };
        assert!(!shared_audio_equal(
            Some(&explicit(&left)),
            Some(&explicit(&right))
        ));
        assert!(!shared_audio_equal(
            Some(&left),
            Some(&speech(json!([sonia])))
        ));
        let distinct = speech(json!([sonia]));
        assert!(spelling_speech_equal(
            Some(&left),
            Some(&distinct),
            SpellingAudioOwner::RegionalVariant
        ));
        assert!(!spelling_speech_equal(
            Some(&overrides(json!([first]))),
            Some(&empty),
            SpellingAudioOwner::RegionalVariant
        ));
    }

    #[test]
    fn spelling_speech_is_independent_and_rejects_invalid_content_or_voices() {
        let path = "/content/pos/0/forms/0/regional_variants/common";
        let mut raw = valid_request();
        raw.pointer_mut(path).unwrap()["spelling"] = json!("hello there");
        let pronunciations = raw.pointer(path).unwrap()["pronunciations"].clone();
        let speech = json!({"content":{"version":2,"text":"hello there","annotations":[{"type":"pause","at":5,"duration_ms":500}]},"voice_profile":{"voices":[{"voice_id":"sonia","enabled":true,"rate_percent":10}]}});
        raw.pointer_mut(path).unwrap()["spelling_speech"] = speech.clone();
        let input = decode_valid(raw.clone());
        assert!(validate_forms(&input.content, StepSaveIntent::Save).is_empty());
        let saved = serde_json::to_value(&input).unwrap();
        assert_eq!(saved.pointer(path).unwrap()["spelling_speech"], speech);
        assert_eq!(
            saved.pointer(path).unwrap()["pronunciations"],
            pronunciations
        );
        for (pointer, value) in [
            ("/content/text", json!("wrong")),
            (
                "/content/annotations",
                json!([{"type":"italic","start":0,"end":2}]),
            ),
            ("/content/annotations/0/at", json!(999)),
            ("/content/annotations/0/duration_ms", json!(0)),
            ("/content/annotations/0/duration_ms", json!(5001)),
            ("/voice_profile/voices/0/rate_percent", json!(101)),
            ("/voice_profile/voices/0/voice_id", json!(" ")),
            (
                "/voice_profile/voices",
                json!([{"voice_id":"sonia","enabled":true,"rate_percent":0},{"voice_id":"sonia","enabled":false,"rate_percent":0}]),
            ),
        ] {
            let mut invalid = raw.clone();
            *invalid.pointer_mut(path).unwrap()["spelling_speech"]
                .pointer_mut(pointer)
                .unwrap() = value;
            let issues = validate_forms(&decode_valid(invalid).content, StepSaveIntent::Save);
            assert!(
                issues.iter().any(|issue| issue.field == "spelling_speech"
                    && issue.step == PersistedWordStep::Forms
                    && issue.node_location.as_ref().unwrap().variant_id.is_some()),
                "{pointer}: {issues:?}"
            );
        }
        for invalid in [
            json!(null),
            json!({"content":{"version":1,"text":"hello there","spans":[],"liaisons":[]},"voice_profile":{"voices":[]}}),
        ] {
            raw.pointer_mut(path).unwrap()["spelling_speech"] = invalid;
            assert!(decode_v3_forms_request::<SaveFormsStepInputV3>(raw.clone()).is_err());
        }
    }

    #[test]
    fn unified_spelling_compares_canonical_annotations_and_rejects_actual_differences() {
        let raw = valid_request();
        let original = raw["content"]["pos"][0]["forms"][0]["regional_variants"]["common"].clone();
        let mut uk = original.clone();
        uk["dialect"] = json!("uk");
        uk["spelling_rich"] = json!({"version":2,"text":"colour","annotations":[
            {"type":"italic","start":2,"end":4},{"type":"italic","start":0,"end":2}
        ]});
        let mut us = original;
        us["dialect"] = json!("us");
        us["spelling_rich"] = json!({"version":2,"text":"colour","annotations":[{"type":"italic","start":0,"end":4}]});
        let mut variants: WordRegionalVariantsV3 =
            serde_json::from_value(json!({"mode":"uk_us","uk":uk,"us":us})).unwrap();
        assert!(regional_variants_match_rules(
            &variants,
            DialectRulesV3::UNIFIED_DISTINGUISH,
            SpellingAudioOwner::Shared
        ));
        let WordRegionalVariantsV3::UkUs { us, .. } = &mut variants else {
            unreachable!()
        };
        us.spelling_rich.as_mut().unwrap().annotations.clear();
        assert!(!regional_variants_match_rules(
            &variants,
            DialectRulesV3::UNIFIED_DISTINGUISH,
            SpellingAudioOwner::Shared
        ));
    }

    fn valid_request() -> Value {
        json!({
            "schema_version": 3,
            "base_revision": 1,
            "intent": "complete",
            "content": {
                "pos": [{
                    "pos_id": "019d2a80-0000-7000-8000-000000000001",
                    "pos": "noun",
                    "forms": [{
                        "id": "019d2a80-0000-7000-8000-000000000002",
                        "form_type": "base",
                        "regional_variants": {
                            "mode": "common",
                            "common": {
                                "id": "019d2a80-0000-7000-8000-000000000003",
                                "dialect": "common",
                                "spelling": "colour",
                                "origin": "manual",
                                "pronunciations": [{
                                    "id": "019d2a80-0000-7000-8000-000000000004",
                                    "dict_phonetic": "/kala/",
                                    "actual_pron": "kala",
                                    "style": "normal"
                                }]
                            }
                        }
                    }],
                    "form_groups": [{
                        "id": "019d2a80-0000-7000-8000-000000000005",
                        "is_regular": true,
                        "scope": "general",
                        "dialect_rules": {
                            "spelling_mode": "unified",
                            "phonetic_mode": "unified"
                        },
                        "members": [{
                            "id": "019d2a80-0000-7000-8000-000000000006",
                            "form_id": "019d2a80-0000-7000-8000-000000000002"
                        }]
                    }]
                }]
            }
        })
    }

    fn decode_valid(value: Value) -> SaveFormsStepInputV3 {
        decode_v3_forms_request(value).expect("valid V3 forms request should decode")
    }

    fn two_common_forms_across_groups() -> Value {
        let mut request = valid_request();
        let mut second_form = request["content"]["pos"][0]["forms"][0].clone();
        second_form["id"] = json!("019d2a80-0000-7000-8000-000000000011");
        second_form["regional_variants"]["common"]["id"] =
            json!("019d2a80-0000-7000-8000-000000000012");
        second_form["regional_variants"]["common"]["pronunciations"][0]["id"] =
            json!("019d2a80-0000-7000-8000-000000000013");
        request["content"]["pos"][0]["forms"]
            .as_array_mut()
            .unwrap()
            .push(second_form);
        request["content"]["pos"][0]["form_groups"]
            .as_array_mut()
            .unwrap()
            .push(json!({
                "id": "019d2a80-0000-7000-8000-000000000007",
                "is_regular": false,
                "scope": "general",
                "dialect_rules": {
                    "spelling_mode": "unified",
                    "phonetic_mode": "unified"
                },
                "members": [{
                    "id": "019d2a80-0000-7000-8000-000000000014",
                    "form_id": "019d2a80-0000-7000-8000-000000000011"
                }]
            }));
        request
    }

    fn uk_us_regional_variants(
        uk_variant_id: &str,
        uk_pronunciation_id: &str,
        us_variant_id: &str,
        us_pronunciation_id: &str,
    ) -> Value {
        json!({
            "mode": "uk_us",
            "uk": {
                "id": uk_variant_id,
                "dialect": "uk",
                "spelling": "colour",
                "origin": "manual",
                "pronunciations": [{
                    "id": uk_pronunciation_id,
                    "dict_phonetic": "/kala/",
                    "actual_pron": "kala",
                    "style": "normal"
                }]
            },
            "us": {
                "id": us_variant_id,
                "dialect": "us",
                "spelling": "color",
                "origin": "manual",
                "pronunciations": [{
                    "id": us_pronunciation_id,
                    "dict_phonetic": "/kalar/",
                    "actual_pron": "kalar",
                    "style": "normal"
                }]
            }
        })
    }

    fn has_code(issues: &[DraftValidationIssue], code: V3ValidationIssueCode) -> bool {
        issues.iter().any(|issue| issue.code == code.as_str())
    }

    #[test]
    fn spelling_regularity_is_optional_strict_and_shared_only_for_unified_spelling() {
        let mut request = valid_request();
        let common = &mut request["content"]["pos"][0]["forms"][0]["regional_variants"]["common"];
        common["is_regular"] = json!(false);
        let decoded = decode_valid(request.clone());
        assert!(validate_forms(&decoded.content, StepSaveIntent::Save).is_empty());
        assert_eq!(
            serde_json::to_value(&decoded).unwrap()["content"]["pos"][0]["forms"][0]["regional_variants"]
                ["common"]["is_regular"],
            false
        );
        request["content"]["pos"][0]["forms"][0]["regional_variants"]["common"]["is_regular"] =
            Value::Null;
        assert!(decode_v3_forms_request::<SaveFormsStepInputV3>(request).is_err());
        let mut request = valid_request();
        let pos = &mut request["content"]["pos"][0];
        pos["forms"][0]["regional_variants"] = uk_us_regional_variants(
            "019d2a80-0000-7000-8000-000000000021",
            "019d2a80-0000-7000-8000-000000000022",
            "019d2a80-0000-7000-8000-000000000023",
            "019d2a80-0000-7000-8000-000000000024",
        );
        pos["forms"][0]["regional_variants"]["uk"]["is_regular"] = json!(false);
        pos["forms"][0]["regional_variants"]["us"]["is_regular"] = json!(true);
        pos["form_groups"][0]["dialect_rules"] =
            json!({"spelling_mode":"distinguish", "phonetic_mode":"distinguish"});
        assert!(
            validate_forms(&decode_valid(request.clone()).content, StepSaveIntent::Save).is_empty()
        );
        request["content"]["pos"][0]["forms"][0]["regional_variants"]["us"]["spelling"] =
            json!("colour");
        request["content"]["pos"][0]["form_groups"][0]["dialect_rules"]["spelling_mode"] =
            json!("unified");
        assert!(!has_code(
            &validate_forms(&decode_valid(request.clone()).content, StepSaveIntent::Save),
            V3ValidationIssueCode::InvalidRegionalVariantShape
        ));
        assert!(has_code(
            &validate_forms(
                &decode_valid(request.clone()).content,
                StepSaveIntent::Complete
            ),
            V3ValidationIssueCode::InvalidRegionalVariantShape
        ));
        request["content"]["pos"][0]["forms"][0]["regional_variants"]["us"]["is_regular"] =
            json!(false);
        assert!(validate_forms(&decode_valid(request).content, StepSaveIntent::Save).is_empty());
    }

    #[test]
    fn wire_order_is_preserved_and_one_form_cannot_join_two_groups() {
        let input = decode_valid(two_common_forms_across_groups());
        assert!(validate_forms(&input.content, input.intent).is_empty());

        let encoded = serde_json::to_value(&input).expect("V3 request should serialize");
        let members = encoded["content"]["pos"][0]["form_groups"]
            .as_array()
            .expect("groups should remain an ordered array");
        assert_eq!(members[0]["id"], "019d2a80-0000-7000-8000-000000000005");
        assert_eq!(members[1]["id"], "019d2a80-0000-7000-8000-000000000007");
        for forbidden in [
            "base_form",
            "parent_form_id",
            "derived_from_form_id",
            "sort_order",
            "headwords",
        ] {
            assert!(!encoded.to_string().contains(forbidden));
        }

        // 英美配置挂在组上，一形只能一组：第二个组再引用同一词形，报在后出现的 membership 上。
        let mut shared = two_common_forms_across_groups();
        shared["content"]["pos"][0]["form_groups"][1]["members"]
            .as_array_mut()
            .unwrap()
            .push(json!({
                "id": "019d2a80-0000-7000-8000-000000000008",
                "form_id": "019d2a80-0000-7000-8000-000000000002"
            }));
        let shared = decode_valid(shared);
        let issues = validate_forms(&shared.content, StepSaveIntent::Save);
        let membership_issues = issues
            .iter()
            .filter(|issue| issue.code == "form_group_membership_invalid")
            .collect::<Vec<_>>();
        assert_eq!(membership_issues.len(), 1);
        assert_eq!(membership_issues[0].field, "form_id");
        assert_eq!(
            membership_issues[0].node_id.to_string(),
            "019d2a80-0000-7000-8000-000000000008"
        );
        let location = membership_issues[0].node_location.as_ref().unwrap();
        assert_eq!(location.membership_id, Some(membership_issues[0].node_id));
        assert_eq!(
            location.form_group_id.map(|id| id.to_string()).as_deref(),
            Some("019d2a80-0000-7000-8000-000000000007")
        );
        assert_eq!(
            location.form_id.map(|id| id.to_string()).as_deref(),
            Some("019d2a80-0000-7000-8000-000000000002")
        );

        let mut repeated_type = valid_request();
        let mut second_form = repeated_type["content"]["pos"][0]["forms"][0].clone();
        second_form["id"] = json!("019d2a80-0000-7000-8000-000000000011");
        second_form["regional_variants"]["common"]["id"] =
            json!("019d2a80-0000-7000-8000-000000000012");
        second_form["regional_variants"]["common"]["pronunciations"][0]["id"] =
            json!("019d2a80-0000-7000-8000-000000000013");
        repeated_type["content"]["pos"][0]["forms"]
            .as_array_mut()
            .unwrap()
            .push(second_form);
        repeated_type["content"]["pos"][0]["form_groups"][0]["members"]
            .as_array_mut()
            .unwrap()
            .push(json!({
                "id": "019d2a80-0000-7000-8000-000000000014",
                "form_id": "019d2a80-0000-7000-8000-000000000011"
            }));
        let repeated_type = decode_valid(repeated_type);
        assert!(
            validate_forms(&repeated_type.content, repeated_type.intent).is_empty(),
            "同 POS/同 group 内多个 base 和同拼写 form 都应合法"
        );
        // 原形留在组里（每组至少一个原形），另加两条同为 plural 的派生词形。
        let mut repeated_non_base = valid_request();
        let mut first_plural = repeated_non_base["content"]["pos"][0]["forms"][0].clone();
        first_plural["id"] = json!("019d2a80-0000-7000-8000-000000000015");
        first_plural["form_type"] = json!("plural");
        first_plural["regional_variants"]["common"]["id"] =
            json!("019d2a80-0000-7000-8000-000000000016");
        first_plural["regional_variants"]["common"]["pronunciations"][0]["id"] =
            json!("019d2a80-0000-7000-8000-000000000017");
        let mut second_plural = first_plural.clone();
        second_plural["id"] = json!("019d2a80-0000-7000-8000-000000000019");
        second_plural["regional_variants"]["common"]["id"] =
            json!("019d2a80-0000-7000-8000-00000000001a");
        second_plural["regional_variants"]["common"]["pronunciations"][0]["id"] =
            json!("019d2a80-0000-7000-8000-00000000001b");
        {
            let forms = repeated_non_base["content"]["pos"][0]["forms"]
                .as_array_mut()
                .unwrap();
            forms.push(first_plural);
            forms.push(second_plural);
        }
        {
            let members = repeated_non_base["content"]["pos"][0]["form_groups"][0]["members"]
                .as_array_mut()
                .unwrap();
            members.push(json!({
                "id": "019d2a80-0000-7000-8000-000000000018",
                "form_id": "019d2a80-0000-7000-8000-000000000015"
            }));
            members.push(json!({
                "id": "019d2a80-0000-7000-8000-00000000001c",
                "form_id": "019d2a80-0000-7000-8000-000000000019"
            }));
        }
        let repeated_non_base = decode_valid(repeated_non_base);
        assert!(
            validate_forms(&repeated_non_base.content, repeated_non_base.intent).is_empty(),
            "同 POS/同 group 内同一非 base form_type 多条应合法"
        );
    }

    #[test]
    fn dialect_rules_apply_per_group() {
        let common = decode_valid(two_common_forms_across_groups());
        assert!(
            validate_forms(&common.content, common.intent).is_empty(),
            "两组都是 common + unified/unified 应合法"
        );

        let mut uk_us = two_common_forms_across_groups();
        uk_us["content"]["pos"][0]["forms"][0]["regional_variants"] = uk_us_regional_variants(
            "019d2a80-0000-7000-8000-000000000021",
            "019d2a80-0000-7000-8000-000000000022",
            "019d2a80-0000-7000-8000-000000000023",
            "019d2a80-0000-7000-8000-000000000024",
        );
        uk_us["content"]["pos"][0]["forms"][1]["regional_variants"] = uk_us_regional_variants(
            "019d2a80-0000-7000-8000-000000000025",
            "019d2a80-0000-7000-8000-000000000026",
            "019d2a80-0000-7000-8000-000000000027",
            "019d2a80-0000-7000-8000-000000000028",
        );
        for group in uk_us["content"]["pos"][0]["form_groups"]
            .as_array_mut()
            .unwrap()
        {
            group["dialect_rules"] = json!({
                "spelling_mode": "distinguish",
                "phonetic_mode": "distinguish"
            });
        }
        let uk_us = decode_valid(uk_us);
        assert!(
            validate_forms(&uk_us.content, uk_us.intent).is_empty(),
            "两组都是 uk_us + distinguish/distinguish 应合法"
        );

        // job 案例：第 1 组英美音标不同（同拼写），第 2 组独立设为不区分，互不牵连。
        let mut independent = two_common_forms_across_groups();
        independent["content"]["pos"][0]["forms"][0]["regional_variants"] = uk_us_regional_variants(
            "019d2a80-0000-7000-8000-000000000041",
            "019d2a80-0000-7000-8000-000000000042",
            "019d2a80-0000-7000-8000-000000000043",
            "019d2a80-0000-7000-8000-000000000044",
        );
        independent["content"]["pos"][0]["forms"][0]["regional_variants"]["us"]["spelling"] =
            json!("colour");
        independent["content"]["pos"][0]["form_groups"][0]["dialect_rules"] = json!({
            "spelling_mode": "unified",
            "phonetic_mode": "distinguish"
        });
        let independent = decode_valid(independent);
        assert!(
            validate_forms(&independent.content, independent.intent).is_empty(),
            "组级规则只管本组词形"
        );

        let mut mismatched_spelling = two_common_forms_across_groups();
        mismatched_spelling["content"]["pos"][0]["forms"][1]["regional_variants"] =
            uk_us_regional_variants(
                "019d2a80-0000-7000-8000-000000000045",
                "019d2a80-0000-7000-8000-000000000046",
                "019d2a80-0000-7000-8000-000000000047",
                "019d2a80-0000-7000-8000-000000000048",
            );
        mismatched_spelling["content"]["pos"][0]["form_groups"][1]["dialect_rules"] = json!({
            "spelling_mode": "unified",
            "phonetic_mode": "distinguish"
        });
        let mismatched_spelling = decode_valid(mismatched_spelling);
        assert!(
            validate_forms(&mismatched_spelling.content, StepSaveIntent::Save)
                .iter()
                .all(|issue| issue.code != "invalid_regional_variant_shape"),
            "草稿保存允许暂存英美词形结构不一致"
        );
        let issue = validate_forms(&mismatched_spelling.content, StepSaveIntent::Complete)
            .into_iter()
            .find(|issue| issue.code == "invalid_regional_variant_shape")
            .expect("unified/distinguish 组必须拒绝 UK/US 异拼写");
        assert_eq!(issue.field, "regional_variants");
        assert_eq!(
            issue.node_id,
            mismatched_spelling.content.pos[0].forms[1].id
        );

        // 第 2 组仍是 unified/unified：组里的 uk_us 词形只报它自己，第 1 组不受牵连。
        let mut mixed = two_common_forms_across_groups();
        mixed["content"]["pos"][0]["forms"][1]["regional_variants"] = uk_us_regional_variants(
            "019d2a80-0000-7000-8000-000000000031",
            "019d2a80-0000-7000-8000-000000000032",
            "019d2a80-0000-7000-8000-000000000033",
            "019d2a80-0000-7000-8000-000000000034",
        );
        let mixed = decode_valid(mixed);
        let preserved = serde_json::to_value(&mixed.content).unwrap();
        assert_eq!(
            preserved["pos"][0]["forms"][0]["regional_variants"]["mode"],
            "common"
        );
        assert_eq!(
            preserved["pos"][0]["forms"][1]["regional_variants"]["mode"],
            "uk_us"
        );
        let save_mode_issues = validate_forms(&mixed.content, StepSaveIntent::Save)
            .into_iter()
            .filter(|issue| issue.code == "invalid_regional_variant_shape")
            .collect::<Vec<_>>();
        assert!(save_mode_issues.is_empty());
        let complete_mode_issues = validate_forms(&mixed.content, StepSaveIntent::Complete)
            .into_iter()
            .filter(|issue| issue.code == "invalid_regional_variant_shape")
            .collect::<Vec<_>>();
        assert_eq!(complete_mode_issues.len(), 1);
        assert_eq!(complete_mode_issues[0].field, "regional_variants");
        assert_eq!(
            complete_mode_issues[0].node_id.to_string(),
            "019d2a80-0000-7000-8000-000000000011"
        );
        let location = complete_mode_issues[0].node_location.as_ref().unwrap();
        assert_eq!(location.pos_id, Some(mixed.content.pos[0].pos_id));
        assert_eq!(location.form_id, Some(complete_mode_issues[0].node_id));
        assert_eq!(location.form_group_id, None);
        assert!(
            validate_forms(&mixed.content, StepSaveIntent::Complete)
                .iter()
                .any(|issue| {
                    issue.code == "invalid_regional_variant_shape"
                        && issue.node_id == complete_mode_issues[0].node_id
                })
        );

        let mut illegal_rules = two_common_forms_across_groups();
        illegal_rules["content"]["pos"][0]["form_groups"][1]["dialect_rules"] = json!({
            "spelling_mode": "distinguish",
            "phonetic_mode": "unified"
        });
        let illegal_content: DraftFormsStepContentV3 =
            serde_json::from_value(illegal_rules["content"].clone()).unwrap();
        let issues = validate_forms(&illegal_content, StepSaveIntent::Save);
        let issue = issues
            .iter()
            .find(|issue| issue.code == "dialect_rules_invalid")
            .expect("distinguish/unified 必须 fail closed");
        assert_eq!(issue.field, "dialect_rules");
        assert_eq!(issue.node_id, illegal_content.pos[0].form_groups[1].id);
        let location = issue.node_location.as_ref().unwrap();
        assert_eq!(location.pos_id, Some(illegal_content.pos[0].pos_id));
        assert_eq!(location.form_group_id, Some(issue.node_id));
        assert_eq!(location.form_id, None);
        assert!(
            issues
                .iter()
                .all(|issue| issue.code != "invalid_regional_variant_shape"),
            "规则非法的组不再拿来查组内词形"
        );
    }

    #[test]
    fn group_rules_and_scope_are_required_and_pos_level_rules_are_rejected() {
        for field in ["dialect_rules", "scope"] {
            let mut request = valid_request();
            request["content"]["pos"][0]["form_groups"][0]
                .as_object_mut()
                .unwrap()
                .remove(field);
            let request_result: Result<SaveFormsStepInputV3, AppError> =
                decode_v3_forms_request(request.clone());
            assert!(request_result.is_err(), "新请求缺组级 {field} 必须失败");
            let stored_result: Result<DraftFormsStepContentV3, _> =
                serde_json::from_value(request["content"].clone());
            assert!(
                stored_result.is_err(),
                "未上线词库已清空，stored V3 也必须带组级 {field}"
            );
        }

        let mut pos_level = valid_request();
        pos_level["content"]["pos"][0]["dialect_rules"] = json!({
            "spelling_mode": "unified",
            "phonetic_mode": "unified"
        });
        let pos_level: Result<SaveFormsStepInputV3, AppError> = decode_v3_forms_request(pos_level);
        assert!(
            pos_level.is_err(),
            "词性上的 dialect_rules 已下沉到组，旧形状必须拒绝"
        );

        let mut unknown_scope = valid_request();
        unknown_scope["content"]["pos"][0]["form_groups"][0]["scope"] = json!("shared");
        let unknown_scope: Result<SaveFormsStepInputV3, AppError> =
            decode_v3_forms_request(unknown_scope);
        assert!(unknown_scope.is_err());
    }

    fn meanings_with_bindings(
        pos_id: Uuid,
        bindings: &[Option<&str>],
    ) -> DraftMeaningsStepContentV3 {
        let senses = bindings
            .iter()
            .enumerate()
            .map(|(index, binding)| {
                let mut sense = json!({
                    "id": format!("019d2a80-0000-7000-8000-0000000007{index:02x}"),
                    "sub_pos": "",
                    "level": "A1",
                    "depends_on_context": false,
                    "definitions": [],
                    "sentences": [],
                    "relations": []
                });
                if let Some(group_id) = binding {
                    sense["form_group_id"] = json!(group_id);
                }
                sense
            })
            .collect::<Vec<_>>();
        serde_json::from_value(json!({
            "sense_groups": [],
            "pos": [{"pos_id": pos_id, "grammar_structures": [], "senses": senses}]
        }))
        .unwrap()
    }

    #[test]
    fn sense_form_group_bindings_follow_scope_and_intent() {
        const GENERAL: &str = "019d2a80-0000-7000-8000-000000000005";
        const DEDICATED: &str = "019d2a80-0000-7000-8000-000000000007";
        let mut request = two_common_forms_across_groups();
        request["content"]["pos"][0]["form_groups"][1]["scope"] = json!("dedicated");
        let forms = decode_valid(request).content;
        let pos_id = forms.pos[0].pos_id;

        // job 案例：Job 词义绑定专用组，其余词义走通用组。
        let bound = meanings_with_bindings(pos_id, &[None, Some(DEDICATED)]);
        assert!(validate_sense_form_groups(&forms, &bound, StepSaveIntent::Complete).is_empty());
        assert_eq!(
            serde_json::to_value(&bound).unwrap()["pos"][0]["senses"][1]["form_group_id"],
            DEDICATED
        );
        assert!(
            serde_json::to_value(&bound).unwrap()["pos"][0]["senses"][0]
                .get("form_group_id")
                .is_none(),
            "未绑定时省略字段，不输出 null"
        );

        // 草稿允许专用组暂时没人绑定；complete 报出来并定位到组卡片。
        let unbound = meanings_with_bindings(pos_id, &[None]);
        assert!(validate_sense_form_groups(&forms, &unbound, StepSaveIntent::Save).is_empty());
        let issues = validate_sense_form_groups(&forms, &unbound, StepSaveIntent::Complete);
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].code, "dedicated_form_group_unused");
        assert_eq!(issues[0].field, "scope");
        assert!(matches!(issues[0].step, PersistedWordStep::Forms));
        assert_eq!(issues[0].node_id.to_string(), DEDICATED);
        let location = issues[0].node_location.as_ref().unwrap();
        assert_eq!(location.pos_id, Some(pos_id));
        assert_eq!(location.form_group_id, Some(issues[0].node_id));
        assert_eq!(location.node_role, "forms.form_group");

        // 结构性错误两个 intent 都拦：绑到通用组、绑到不存在的组。
        let missing = Uuid::now_v7().to_string();
        for target in [GENERAL, missing.as_str()] {
            let invalid = meanings_with_bindings(pos_id, &[Some(target), Some(DEDICATED)]);
            for intent in [StepSaveIntent::Save, StepSaveIntent::Complete] {
                let issues = validate_sense_form_groups(&forms, &invalid, intent);
                assert_eq!(issues.len(), 1, "target={target}");
                assert_eq!(issues[0].code, "sense_form_group_invalid");
                assert_eq!(issues[0].field, "form_group_id");
                assert!(matches!(issues[0].step, PersistedWordStep::Meanings));
                assert_eq!(issues[0].node_id, invalid.pos[0].senses[0].id);
            }
        }

        // 绑到别的词性的专用组同样非法。
        let mut two_pos = forms.clone();
        let mut second_pos = two_pos.pos[0].clone();
        second_pos.pos_id = Uuid::now_v7();
        for group in &mut second_pos.form_groups {
            group.id = Uuid::now_v7();
        }
        two_pos.pos.push(second_pos);
        let cross_pos = meanings_with_bindings(two_pos.pos[1].pos_id, &[Some(DEDICATED)]);
        assert!(has_code(
            &validate_sense_form_groups(&two_pos, &cross_pos, StepSaveIntent::Save),
            V3ValidationIssueCode::SenseFormGroupInvalid
        ));

        // 词性没有通用组时，没绑定的词义无组可用：complete 定位到词义卡片。
        let mut all_dedicated = forms.clone();
        all_dedicated.pos[0].form_groups[0].scope = FormGroupScopeV3::Dedicated;
        let partly_bound = meanings_with_bindings(pos_id, &[Some(GENERAL), Some(DEDICATED), None]);
        assert!(
            validate_sense_form_groups(&all_dedicated, &partly_bound, StepSaveIntent::Save)
                .is_empty()
        );
        let issues =
            validate_sense_form_groups(&all_dedicated, &partly_bound, StepSaveIntent::Complete);
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].code, "sense_form_group_required");
        assert_eq!(issues[0].field, "form_group_id");
        assert!(matches!(issues[0].step, PersistedWordStep::Meanings));
        assert_eq!(issues[0].node_id, partly_bound.pos[0].senses[2].id);
    }

    #[test]
    fn multi_group_bindings_validate_each_edge_and_empty_array_overrides_legacy() {
        let mut forms = decode_valid(two_common_forms_across_groups()).content;
        for group in &mut forms.pos[0].form_groups {
            group.scope = FormGroupScopeV3::Dedicated;
        }
        let ids = forms.pos[0]
            .form_groups
            .iter()
            .map(|group| group.id)
            .collect::<Vec<_>>();
        let mut meanings = meanings_with_bindings(forms.pos[0].pos_id, &[None]);
        meanings.pos[0].senses[0].form_group_ids = Some(ids.clone());
        assert!(validate_sense_form_groups(&forms, &meanings, StepSaveIntent::Complete).is_empty());
        meanings.pos[0].senses[0].form_group_ids = Some(vec![ids[0], ids[0]]);
        assert!(has_code(
            &validate_sense_form_groups(&forms, &meanings, StepSaveIntent::Save),
            V3ValidationIssueCode::SenseFormGroupInvalid
        ));
        meanings.pos[0].senses[0].form_group_ids = Some(vec![ids[0], Uuid::now_v7()]);
        assert!(has_code(
            &validate_sense_form_groups(&forms, &meanings, StepSaveIntent::Save),
            V3ValidationIssueCode::SenseFormGroupInvalid
        ));
        meanings.pos[0].senses[0].form_group_id = Some(ids[0]);
        meanings.pos[0].senses[0].form_group_ids = Some(vec![]);
        assert!(meanings.pos[0].senses[0].bound_form_group_ids().is_empty());
    }

    #[test]
    fn every_part_accepts_every_fixed_form_type() {
        for pos in [
            "noun",
            "pronoun",
            "preposition",
            "interjection",
            "custom_part",
        ] {
            for form_type in [
                "base",
                "third_person_singular",
                "present_participle",
                "past_tense",
                "past_participle",
                "plural",
                "comparative",
                "superlative",
            ] {
                let mut request = valid_request();
                request["content"]["pos"][0]["pos"] = json!(pos);
                request["content"]["pos"][0]["forms"][0]["form_type"] = json!(form_type);
                let input = decode_valid(request);
                assert!(
                    validate_forms(&input.content, StepSaveIntent::Save).is_empty(),
                    "{pos} + {form_type} must be valid"
                );
            }
        }
    }

    #[test]
    fn invalid_form_type_code_fails_closed_with_a_contract_error() {
        let mut request = valid_request();
        request["content"]["pos"][0]["pos"] = json!("pronoun");
        request["content"]["pos"][0]["forms"][0]["form_type"] = json!("invalid-code");
        let decoded: Result<SaveFormsStepInputV3, AppError> = decode_v3_forms_request(request);
        assert!(decoded.is_err());
    }

    #[test]
    fn duplicate_membership_and_cross_pos_membership_are_rejected_with_stable_locations() {
        let mut duplicate = valid_request();
        duplicate["content"]["pos"][0]["form_groups"][0]["members"] = json!([{
            "id": "019d2a80-0000-7000-8000-000000000006",
            "form_id": "019d2a80-0000-7000-8000-000000000002"
        }, {
            "id": "019d2a80-0000-7000-8000-000000000009",
            "form_id": "019d2a80-0000-7000-8000-000000000002"
        }]);
        let duplicate = decode_valid(duplicate);
        let issues = validate_forms(&duplicate.content, duplicate.intent);
        let issue = issues
            .iter()
            .find(|issue| issue.code == "form_group_membership_invalid")
            .expect("duplicate membership should be rejected");
        let location = issue
            .node_location
            .as_ref()
            .expect("membership issue should include a stable location");
        assert_eq!(location.membership_id, Some(issue.node_id));
        assert!(location.form_id.is_some());
        assert!(location.form_group_id.is_some());

        let mut cross_pos = valid_request();
        let form = cross_pos["content"]["pos"][0]["forms"][0].clone();
        cross_pos["content"]["pos"]
            .as_array_mut()
            .unwrap()
            .push(json!({
                "pos_id": "019d2a80-0000-7000-8000-000000000010",
                "pos": "verb",
                "forms": [form],
                "form_groups": []
            }));
        cross_pos["content"]["pos"][0]["forms"] = json!([]);
        let cross_pos = decode_valid(cross_pos);
        let issues = validate_forms(&cross_pos.content, StepSaveIntent::Save);
        assert!(has_code(
            &issues,
            V3ValidationIssueCode::FormGroupMembershipInvalid
        ));
    }

    #[test]
    fn draft_allows_zero_or_empty_groups_but_complete_rejects_orphans_and_empty_groups() {
        let no_pos = DraftFormsStepContentV3 {
            pos: Vec::new(),
            shared: None,
        };
        assert!(validate_forms(&no_pos, StepSaveIntent::Save).is_empty());
        assert!(has_code(
            &validate_forms(&no_pos, StepSaveIntent::Complete),
            V3ValidationIssueCode::PosRequired
        ));

        let empty_draft = DraftFormsStepContentV3 {
            shared: None,
            pos: vec![crate::lexicon::dto::WordPosFormsV3 {
                pos_id: Uuid::now_v7(),
                pos: "noun".to_owned(),
                forms: Vec::new(),
                form_groups: Vec::new(),
            }],
        };
        assert!(validate_forms(&empty_draft, StepSaveIntent::Save).is_empty());
        assert!(has_code(
            &validate_forms(&empty_draft, StepSaveIntent::Complete),
            V3ValidationIssueCode::FormGroupRequired
        ));

        let mut orphan = valid_request();
        orphan["content"]["pos"][0]["form_groups"] = json!([{
            "id": "019d2a80-0000-7000-8000-000000000005",
            "is_regular": true,
            "scope": "general",
            "dialect_rules": {"spelling_mode": "unified", "phonetic_mode": "unified"},
            "members": []
        }]);
        let orphan = decode_valid(orphan);
        let issues = validate_forms(&orphan.content, orphan.intent);
        assert!(has_code(&issues, V3ValidationIssueCode::EmptyFormGroup));
        assert!(has_code(&issues, V3ValidationIssueCode::OrphanForm));
    }

    #[test]
    fn complete_requires_the_first_form_group_to_keep_a_base_form() {
        // 只有第 1 组必须有原形：缺了原形这个词就没有落脚点；第 2 组起可只有屈折形。
        let mut without_base = two_common_forms_across_groups();
        for form in without_base["content"]["pos"][0]["forms"]
            .as_array_mut()
            .unwrap()
        {
            form["form_type"] = json!("plural");
        }

        let mut draft = without_base.clone();
        draft["intent"] = json!("save");
        let draft = decode_valid(draft);
        assert!(!has_code(
            &validate_forms(&draft.content, draft.intent),
            V3ValidationIssueCode::BaseFormRequiredInGroup
        ));

        let complete = decode_valid(without_base);
        let issues = validate_forms(&complete.content, complete.intent);
        // 两个组都缺原形，只有第 1 组要报出来。
        assert_eq!(
            issues
                .iter()
                .filter(|item| {
                    item.code == V3ValidationIssueCode::BaseFormRequiredInGroup.as_str()
                })
                .count(),
            1
        );

        // 第 1 组保留原形、第 2 组没有原形：这条规则应放行。
        let mut second_without_base = two_common_forms_across_groups();
        for form in second_without_base["content"]["pos"][0]["forms"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .skip(1)
        {
            form["form_type"] = json!("plural");
        }
        let second_without_base = decode_valid(second_without_base);
        assert!(!has_code(
            &validate_forms(&second_without_base.content, second_without_base.intent),
            V3ValidationIssueCode::BaseFormRequiredInGroup
        ));

        // 原封不动的请求里每组都挂着原形，不该被这条规则误伤。
        let intact = decode_valid(two_common_forms_across_groups());
        assert!(!has_code(
            &validate_forms(&intact.content, intact.intent),
            V3ValidationIssueCode::BaseFormRequiredInGroup
        ));

        // 空组已经由 empty_form_group 说明白了，不再叠一条缺原形。
        let mut empty_group = two_common_forms_across_groups();
        empty_group["content"]["pos"][0]["form_groups"][1]["members"] = json!([]);
        let empty_group = decode_valid(empty_group);
        let issues = validate_forms(&empty_group.content, empty_group.intent);
        assert!(has_code(&issues, V3ValidationIssueCode::EmptyFormGroup));
        assert!(!has_code(
            &issues,
            V3ValidationIssueCode::BaseFormRequiredInGroup
        ));

        // 第 1 组（组 0）空时，empty_form_group 命中后 else if 短路，不叠报缺原形。
        let mut empty_first_group = two_common_forms_across_groups();
        empty_first_group["content"]["pos"][0]["form_groups"][0]["members"] = json!([]);
        let empty_first_group = decode_valid(empty_first_group);
        let issues = validate_forms(&empty_first_group.content, empty_first_group.intent);
        assert!(has_code(&issues, V3ValidationIssueCode::EmptyFormGroup));
        assert!(!has_code(
            &issues,
            V3ValidationIssueCode::BaseFormRequiredInGroup
        ));
    }

    #[test]
    fn regional_shape_form_type_and_legacy_fields_fail_closed() {
        let mut missing_us = valid_request();
        missing_us["content"]["pos"][0]["forms"][0]["regional_variants"] = json!({
            "mode": "uk_us",
            "uk": {
                "id": "019d2a80-0000-7000-8000-000000000003",
                "dialect": "uk",
                "spelling": "colour",
                "origin": "manual",
                "pronunciations": []
            }
        });
        let error = decode_v3_forms_request::<SaveFormsStepInputV3>(missing_us)
            .expect_err("draft uk_us must contain both stable nodes");
        assert_eq!(error.code(), ErrorCode::ValidationFailed);

        let mut mixed = valid_request();
        mixed["content"]["pos"][0]["forms"][0]["regional_variants"]["uk"] = json!({});
        assert!(decode_v3_forms_request::<SaveFormsStepInputV3>(mixed).is_err());

        for (field, value) in [
            ("form_type", json!("invalid-inflection")),
            ("sort_order", json!(1)),
            ("headwords", json!({"mode": "unified", "common": "colour"})),
        ] {
            let mut request = valid_request();
            request["content"]["pos"][0]["forms"][0][field] = value;
            assert!(
                decode_v3_forms_request::<SaveFormsStepInputV3>(request).is_err(),
                "{field} must fail closed"
            );
        }
    }

    #[test]
    fn identical_pronunciation_content_can_use_distinct_node_ids() {
        let mut request = valid_request();
        let path = "/content/pos/0/forms/0/regional_variants/common/pronunciations";
        let rows = request.pointer_mut(path).unwrap().as_array_mut().unwrap();
        let mut second = rows[0].clone();
        second["id"] = json!("019d2a80-0000-7000-8000-000000000009");
        rows.push(second);

        let valid = decode_valid(request.clone());
        assert!(validate_forms(&valid.content, StepSaveIntent::Save).is_empty());
        assert!(validate_forms(&valid.content, StepSaveIntent::Complete).is_empty());

        let rows = request.pointer_mut(path).unwrap().as_array_mut().unwrap();
        rows[1]["id"] = rows[0]["id"].clone();
        let repeated_id = decode_valid(request);
        assert!(has_code(
            &validate_forms(&repeated_id.content, repeated_id.intent),
            V3ValidationIssueCode::DuplicateNodeId
        ));
    }

    #[test]
    fn ups_source_and_phrase_metadata_round_trip_without_changing_legacy_wire() {
        use crate::lexicon::dto::PronunciationSynthesisV3;
        let legacy = json!({"alphabet":"ups","ipa":"kæt","ups":"K AE T"});
        let decoded: PronunciationSynthesisV3 = serde_json::from_value(legacy.clone()).unwrap();
        assert_eq!(serde_json::to_value(decoded).unwrap(), legacy);
        let mut raw = valid_request();
        let variant = "/content/pos/0/forms/0/regional_variants/common";
        raw.pointer_mut(variant).unwrap()["spelling"] = json!("hello cat");
        let path = format!("{variant}/pronunciations/0");
        raw.pointer_mut(&path).unwrap()["synthesis"] = json!({"alphabet":"ups","ipa":"","ups":"H AX . S1 L O K AE T","use_spelling":false,"ups_locale":"en-US","ups_words":[{"text":"hello","phoneme":"H AX . S1 L O"},{"text":"cat","phoneme":"K AE T"}]});
        let request = decode_valid(raw.clone());
        assert!(validate_forms(&request.content, StepSaveIntent::Complete).is_empty());
        let serialized = serde_json::to_value(request.content).unwrap();
        assert_eq!(serialized.pointer("/pos/0/forms/0/regional_variants/common/pronunciations/0/synthesis/ups_words/1/text").unwrap(), "cat");
        raw.pointer_mut(variant).unwrap()["spelling"] = json!("hello");
        assert!(
            validate_forms(&decode_valid(raw.clone()).content, StepSaveIntent::Complete)
                .iter()
                .any(|problem| problem.field == "synthesis.ups")
        );
        raw.pointer_mut(variant).unwrap()["spelling"] = json!("hello dog");
        assert!(
            validate_forms(&decode_valid(raw.clone()).content, StepSaveIntent::Complete)
                .iter()
                .any(|problem| problem.field == "synthesis.ups")
        );
        raw.pointer_mut(&path).unwrap()["synthesis"]["use_spelling"] = json!(true);
        assert!(
            validate_forms(&decode_valid(raw.clone()).content, StepSaveIntent::Complete).is_empty()
        );
        raw.pointer_mut(&path).unwrap()["synthesis"]["ups_words"] =
            json!([{"text":"hello","phoneme":"K\nT"}]);
        assert!(
            validate_forms(&decode_valid(raw).content, StepSaveIntent::Save)
                .iter()
                .any(|problem| problem.field == "synthesis.ups")
        );
    }

    #[test]
    fn new_common_candidates_require_accent_confirmation_without_rewriting_legacy() {
        let mut raw = valid_request();
        let path = "/content/pos/0/forms/0/regional_variants/common/pronunciations/0";
        raw.pointer_mut(path).unwrap()["synthesis"] =
            json!({"alphabet":"ipa","ipa":"kæt","ups":"","use_spelling":false});
        assert!(
            validate_forms(&decode_valid(raw.clone()).content, StepSaveIntent::Save).is_empty()
        );
        assert!(
            validate_forms(&decode_valid(raw.clone()).content, StepSaveIntent::Complete)
                .iter()
                .any(|problem| problem.field == "synthesis.ipa")
        );
        raw.pointer_mut(path).unwrap()["synthesis"]
            .as_object_mut()
            .unwrap()
            .remove("use_spelling");
        assert!(
            validate_forms(&decode_valid(raw.clone()).content, StepSaveIntent::Complete)
                .iter()
                .any(|problem| problem.field == "synthesis.ipa")
        );
        raw.pointer_mut(path).unwrap()["synthesis"]["ipa_locale"] = json!("en-US");
        assert!(
            validate_forms(&decode_valid(raw.clone()).content, StepSaveIntent::Complete).is_empty()
        );
        raw.pointer_mut(path).unwrap()["synthesis"]["ups"] = json!("K AE T");
        assert!(
            validate_forms(&decode_valid(raw.clone()).content, StepSaveIntent::Complete)
                .iter()
                .any(|problem| problem.field == "synthesis.ups")
        );
        raw.pointer_mut(path).unwrap()["synthesis"]["ups_locale"] = json!("en-US");
        assert!(
            !validate_forms(&decode_valid(raw.clone()).content, StepSaveIntent::Complete)
                .iter()
                .any(|problem| problem.field == "synthesis.ups")
        );
        raw.pointer_mut(path).unwrap()["synthesis"]["ipa_locale"] = json!("en-AU");
        assert!(decode_v3_forms_request::<SaveFormsStepInputV3>(raw).is_err());
    }

    #[test]
    fn empty_legacy_synthesis_remains_valid_without_an_accent() {
        let mut raw = valid_request();
        let path = "/content/pos/0/forms/0/regional_variants/common/pronunciations/0";
        raw.pointer_mut(path).unwrap()["synthesis"] = json!({"alphabet":"ipa","ipa":"","ups":""});
        assert!(validate_forms(&decode_valid(raw).content, StepSaveIntent::Complete).is_empty());
    }

    #[test]
    fn explicit_dialect_rejects_other_accent_but_spelling_source_is_independent() {
        use crate::lexicon::dto::WordPronunciationV3;
        let raw = valid_request();
        let mut pronunciation: WordPronunciationV3 = serde_json::from_value(
            raw.pointer("/content/pos/0/forms/0/regional_variants/common/pronunciations/0")
                .unwrap()
                .clone(),
        )
        .unwrap();
        pronunciation.synthesis = Some(serde_json::from_value(json!({"alphabet":"ipa","ipa":"kæt","ups":"","ipa_locale":"en-US","use_spelling":false})).unwrap());
        for (dialect, spelling_source, rejected) in [
            (Dialect::Uk, false, true),
            (Dialect::Us, false, false),
            (Dialect::Uk, true, false),
        ] {
            pronunciation.synthesis.as_mut().unwrap().use_spelling = Some(spelling_source);
            let mut issues = Vec::new();
            validate_variant(
                Uuid::new_v4(),
                Uuid::new_v4(),
                Uuid::new_v4(),
                dialect,
                "cat",
                None,
                None,
                std::slice::from_ref(&pronunciation),
                true,
                &mut HashMap::new(),
                &mut issues,
            );
            assert_eq!(
                issues.iter().any(|issue| issue.field == "synthesis.ipa"),
                rejected
            );
        }
    }

    #[test]
    fn manual_source_selection_validates_only_the_selected_source() {
        let mut raw = valid_request();
        let path = "/content/pos/0/forms/0/regional_variants/common/pronunciations/0";
        raw.pointer_mut(path).unwrap()["synthesis"] = json!({
            "alphabet":"ipa", "use_spelling":false, "ipa":"", "ups":"",
            "uk":{"ipa":"kæt", "ups":"K AE T"},
            "us":{"ipa":"kæt", "ups":""}
        });
        assert!(
            validate_forms(&decode_valid(raw.clone()).content, StepSaveIntent::Complete).is_empty()
        );
        raw.pointer_mut(path).unwrap()["synthesis"]["uk"]["ipa"] = json!("");
        assert!(
            validate_forms(&decode_valid(raw.clone()).content, StepSaveIntent::Complete)
                .iter()
                .any(|issue| issue.field == "synthesis.uk.ipa")
        );
        raw.pointer_mut(path).unwrap()["synthesis"]["uk"]["ipa"] = json!("kæt");
        raw.pointer_mut(path).unwrap()["synthesis"]["alphabet"] = json!("ups");
        assert!(
            validate_forms(&decode_valid(raw.clone()).content, StepSaveIntent::Complete)
                .iter()
                .any(|issue| issue.field == "synthesis.us.ups")
        );
        raw.pointer_mut(path).unwrap()["synthesis"]["use_spelling"] = json!(true);
        assert!(validate_forms(&decode_valid(raw).content, StepSaveIntent::Complete).is_empty());
    }

    #[test]
    fn synthesis_dual_accent_round_trip_and_selected_side_validation() {
        let mut raw = valid_request();
        let path = "/content/pos/0/forms/0/regional_variants/common/pronunciations/0/synthesis";
        raw.pointer_mut("/content/pos/0/forms/0/regional_variants/common/pronunciations/0")
            .unwrap()["synthesis"] = json!({"alphabet":"ipa", "use_spelling":false, "ipa":"", "ups":"",
                "uk":{"ipa":"fɑː", "ups":"F AA"}, "us":{"ipa":"fɑɹ", "ups":"F AA R"}});
        let decoded = decode_v3_forms_request::<SaveFormsStepInputV3>(raw.clone());
        assert!(
            decoded.is_ok(),
            "dual accent candidates must be accepted: {decoded:?}"
        );
        let request = decoded.unwrap();
        assert!(validate_forms(&request.content, StepSaveIntent::Complete).is_empty());
        let value = serde_json::to_value(request).unwrap();
        assert_eq!(value.pointer(path), raw.pointer(path));
        let mut missing_side = raw.clone();
        missing_side
            .pointer_mut(path)
            .unwrap()
            .as_object_mut()
            .unwrap()
            .remove("us");
        missing_side.pointer_mut(path).unwrap()["ipa"] = json!("legacy-unknown");
        assert!(
            validate_forms(
                &decode_valid(missing_side).content,
                StepSaveIntent::Complete
            )
            .iter()
            .any(|issue| issue.field == "synthesis.us.ipa")
        );
        raw.pointer_mut(path).unwrap()["us"]["ipa"] = json!("");
        for omit_source in [true, false] {
            let mut missing_source = raw.clone();
            missing_source
                .pointer_mut(path)
                .unwrap()
                .as_object_mut()
                .unwrap()
                .remove("us");
            if omit_source {
                missing_source
                    .pointer_mut(path)
                    .unwrap()
                    .as_object_mut()
                    .unwrap()
                    .remove("use_spelling");
            } else {
                missing_source.pointer_mut(path).unwrap()["use_spelling"] = Value::Null;
            }
            assert!(
                validate_forms(
                    &decode_valid(missing_source).content,
                    StepSaveIntent::Complete
                )
                .iter()
                .any(|issue| issue.field == "synthesis.us.ipa")
            );
        }
        let request = decode_valid(raw.clone());
        assert!(validate_forms(&request.content, StepSaveIntent::Save).is_empty());
        assert!(
            validate_forms(&request.content, StepSaveIntent::Complete)
                .iter()
                .any(|issue| issue.field == "synthesis.us.ipa")
        );
        raw.pointer_mut(path).unwrap()["use_spelling"] = json!(true);
        assert!(
            validate_forms(&decode_valid(raw.clone()).content, StepSaveIntent::Complete).is_empty()
        );
        raw.pointer_mut(path).unwrap()["uk"]["ups"] = json!("A".repeat(1601));
        assert!(
            validate_forms(&decode_valid(raw.clone()).content, StepSaveIntent::Save)
                .iter()
                .any(|issue| issue.field == "synthesis.uk.ups")
        );
        raw.pointer_mut(path).unwrap()["us"]["unexpected"] = json!(true);
        assert!(decode_v3_forms_request::<SaveFormsStepInputV3>(raw).is_err());
    }

    #[test]
    fn synthesis_regional_variants_require_only_their_own_accent() {
        let mut raw = valid_request();
        raw["content"]["pos"][0]["forms"][0]["regional_variants"] = uk_us_regional_variants(
            "019d2a80-0000-7000-8000-000000000003",
            "019d2a80-0000-7000-8000-000000000004",
            "019d2a80-0000-7000-8000-000000000007",
            "019d2a80-0000-7000-8000-000000000008",
        );
        raw["content"]["pos"][0]["form_groups"][0]["dialect_rules"] =
            json!({"spelling_mode":"distinguish", "phonetic_mode":"distinguish"});
        let regional = &mut raw["content"]["pos"][0]["forms"][0]["regional_variants"];
        regional["uk"]["pronunciations"][0]["synthesis"] = json!({
            "alphabet":"ipa", "use_spelling":false, "ipa":"", "ups":"",
            "uk":{"ipa":"kʌlə", "ups":"K AH L AH"}
        });
        regional["us"]["pronunciations"][0]["synthesis"] = json!({
            "alphabet":"ipa", "use_spelling":false, "ipa":"", "ups":"",
            "us":{"ipa":"kʌlɚ", "ups":"K AH L ER"}
        });
        let issues = validate_forms(&decode_valid(raw.clone()).content, StepSaveIntent::Complete);
        assert!(issues.is_empty(), "{issues:?}");
        raw["content"]["pos"][0]["forms"][0]["regional_variants"]["us"]["pronunciations"][0]["synthesis"]
            ["us"]["ipa"] = json!("");
        assert!(
            validate_forms(&decode_valid(raw).content, StepSaveIntent::Complete)
                .iter()
                .any(|issue| issue.field == "synthesis.us.ipa")
        );
    }

    #[test]
    fn selected_recordings_replace_only_their_accents_synthesis_requirements() {
        let mut raw = valid_request();
        let path = "/content/pos/0/forms/0/regional_variants/common/pronunciations/0";
        raw.pointer_mut(path).unwrap()["synthesis"] = json!({
            "alphabet":"ups", "use_spelling":false, "ipa":"", "ups":"",
            "uk":{"ipa":"", "ups":""}, "us":{"ipa":"", "ups":""}
        });
        let recording = |locale: &str| {
            json!({
                "id":Uuid::now_v7(), "is_default":true, "locale":locale,"gender":"female",
                "content_type":"audio/mpeg","size_bytes":3,"duration_ms":null,
                "original_name":"fixture.mp3","created_at":"2026-11-12T00:00:00Z"
            })
        };
        raw.pointer_mut(path).unwrap()["audio_assets"] = json!([recording("en-GB")]);
        let issues = validate_forms(&decode_valid(raw.clone()).content, StepSaveIntent::Complete);
        assert!(
            !issues.iter().any(|i| i.field == "synthesis.uk.ups"),
            "{issues:?}"
        );
        assert!(
            issues.iter().any(|i| i.field == "synthesis.us.ups"),
            "{issues:?}"
        );
        raw.pointer_mut(path).unwrap()["audio_assets"]
            .as_array_mut()
            .unwrap()
            .push(recording("en-US"));
        let issues = validate_forms(&decode_valid(raw.clone()).content, StepSaveIntent::Complete);
        assert!(issues.is_empty(), "{issues:?}");
        raw.pointer_mut(path).unwrap()["synthesis"]["uk"]["source"] = json!("ups");
        raw.pointer_mut(path).unwrap()["synthesis"]["us"]["source"] = json!("ups");
        let issues = validate_forms(&decode_valid(raw.clone()).content, StepSaveIntent::Complete);
        assert!(
            issues.iter().any(|i| i.field == "synthesis.uk.ups"),
            "explicit source must not use cached recordings: {issues:?}"
        );
        assert!(
            issues.iter().any(|i| i.field == "synthesis.us.ups"),
            "{issues:?}"
        );
        raw.pointer_mut(path).unwrap()["synthesis"]["uk"]["source"] = json!("none");
        raw.pointer_mut(path).unwrap()["synthesis"]["us"]["source"] = json!("upload");
        raw.pointer_mut(path).unwrap()["audio_assets"][1]["is_default"] = json!(false);
        let issues = validate_forms(&decode_valid(raw).content, StepSaveIntent::Complete);
        assert!(
            issues.iter().any(|i| i.field == "synthesis.us.source"),
            "explicitly cancelled recordings are not an active upload pool: {issues:?}"
        );
        assert!(
            !issues.iter().any(|i| i.field == "synthesis.uk.ups"),
            "paused side is not required"
        );
    }

    #[test]
    fn synthesis_draft_complete_and_strict_wire_contract() {
        let mut raw = valid_request();
        raw["intent"] = json!("save");
        let path = "/content/pos/0/forms/0/regional_variants/common/pronunciations/0";
        raw.pointer_mut(path).unwrap()["synthesis"] =
            json!({"alphabet":"ups","ipa":"kæt","ups":""});
        let draft = decode_valid(raw.clone());
        assert!(validate_forms(&draft.content, StepSaveIntent::Save).is_empty());
        assert!(
            validate_forms(&draft.content, StepSaveIntent::Complete)
                .iter()
                .any(|issue| issue.field == "synthesis.ups")
        );
        raw.pointer_mut(path).unwrap()["synthesis"]["ups"] = json!("K AE T");
        raw.pointer_mut(path).unwrap()["synthesis"]["ipa_locale"] = json!("en-US");
        raw.pointer_mut(path).unwrap()["synthesis"]["ups_locale"] = json!("en-US");
        let complete = decode_valid(raw.clone());
        assert!(validate_forms(&complete.content, StepSaveIntent::Complete).is_empty());
        raw.pointer_mut(path).unwrap()["synthesis"]["ups"] = json!("A".repeat(1601));
        assert!(
            validate_forms(&decode_valid(raw.clone()).content, StepSaveIntent::Save)
                .iter()
                .any(|issue| issue.field == "synthesis.ups")
        );
        raw.pointer_mut(path).unwrap()["synthesis"]["unexpected"] = json!(true);
        assert!(decode_v3_forms_request::<SaveFormsStepInputV3>(raw).is_err());
        let legacy = decode_valid(valid_request());
        assert!(
            !serde_json::to_value(legacy.content)
                .unwrap()
                .to_string()
                .contains("synthesis")
        );
    }

    #[test]
    fn draft_can_omit_style_but_complete_reports_pronunciation_required_at_the_row() {
        let mut request = valid_request();
        request["intent"] = json!("save");
        request["content"]["pos"][0]["forms"][0]["regional_variants"]["common"]["pronunciations"]
            [0]
        .as_object_mut()
        .unwrap()
        .remove("style");
        let draft = decode_valid(request);
        assert!(validate_forms(&draft.content, draft.intent).is_empty());

        let issues = validate_forms(&draft.content, StepSaveIntent::Complete);
        let issue = issues
            .iter()
            .find(|issue| issue.field == "style")
            .expect("complete must locate the missing style");
        assert_eq!(
            issue.code,
            V3ValidationIssueCode::PronunciationRequired.as_str()
        );
        assert_eq!(
            issue
                .node_location
                .as_ref()
                .and_then(|location| location.pronunciation_id),
            Some(issue.node_id)
        );

        let mut null_style = valid_request();
        null_style["content"]["pos"][0]["forms"][0]["regional_variants"]["common"]["pronunciations"]
            [0]["style"] = Value::Null;
        assert!(
            decode_v3_forms_request::<SaveFormsStepInputV3>(null_style).is_err(),
            "formal draft wire represents unselected style by omission, not null"
        );
    }

    #[test]
    fn shared_text_and_node_limits_are_checked_before_the_storage_gate() {
        let mut boundary = valid_request();
        boundary["content"]["pos"][0]["forms"][0]["regional_variants"]["common"]["spelling"] =
            json!("a".repeat(MAX_HEADWORD_CODEPOINTS));
        let boundary = decode_valid(boundary);
        assert!(!has_code(
            &validate_forms(&boundary.content, boundary.intent),
            V3ValidationIssueCode::ContentLimitExceeded
        ));

        let mut too_long = valid_request();
        too_long["content"]["pos"][0]["forms"][0]["regional_variants"]["common"]["spelling"] =
            json!("a".repeat(MAX_HEADWORD_CODEPOINTS + 1));
        let too_long = decode_valid(too_long);
        assert!(has_code(
            &validate_forms(&too_long.content, too_long.intent),
            V3ValidationIssueCode::ContentLimitExceeded
        ));

        let mut oversized = decode_valid(valid_request());
        let pronunciation = oversized.content.pos[0].forms[0].regional_variants.clone();
        let WordRegionalVariantsV3::Common { common } = pronunciation else {
            unreachable!()
        };
        let template = common.pronunciations[0].clone();
        let WordRegionalVariantsV3::Common { common } =
            &mut oversized.content.pos[0].forms[0].regional_variants
        else {
            unreachable!()
        };
        while common.pronunciations.len() <= MAX_ENTRY_NODES {
            let mut row = template.clone();
            row.id = Uuid::now_v7();
            row.dict_phonetic = format!("/{} /", common.pronunciations.len());
            row.actual_pron = common.pronunciations.len().to_string();
            common.pronunciations.push(row);
        }
        assert!(has_code(
            &validate_forms(&oversized.content, StepSaveIntent::Save),
            V3ValidationIssueCode::ContentLimitExceeded
        ));

        let mut component_oversized = decode_valid(valid_request()).content;
        let WordRegionalVariantsV3::Common { common } =
            &mut component_oversized.pos[0].forms[0].regional_variants
        else {
            unreachable!()
        };
        common.component_usages = (0..MAX_ENTRY_NODES)
            .map(|index| PhraseComponentUsageV3::Unresolved {
                id: Uuid::now_v7(),
                literal: format!("component-{index}"),
            })
            .collect();
        assert!(has_code(
            &validate_aggregate_node_limit(
                &component_oversized,
                &DraftMeaningsStepContentV3::default(),
            ),
            V3ValidationIssueCode::ContentLimitExceeded
        ));
    }

    #[test]
    fn meanings_reject_extra_keys_and_enforce_node_limits() {
        let value = json!({
            "schema_version": 3,
            "base_revision": 1,
            "intent": "save",
            "content": {
                "sense_groups": [],
                "pos": [],
                "unexpected": true
            }
        });
        assert!(
            decode_v3_meanings_request::<crate::lexicon::dto::SaveMeaningsStepInputV3>(value)
                .is_err()
        );
        assert!(
            serde_json::from_value::<DraftMeaningsStepContentV3>(json!({
                "sense_groups": [],
                "pos": [],
                "unexpected": true
            }))
            .is_err(),
            "完整内容模型不接受旧聚合的宽松反序列化"
        );

        let mut oversized: crate::lexicon::dto::SaveMeaningsStepInputV3 =
            decode_v3_meanings_request(json!({
                "schema_version": 3,
                "base_revision": 1,
                "intent": "save",
                "content": {"sense_groups": [], "pos": []}
            }))
            .unwrap();
        oversized.content.sense_groups = (0..=MAX_ENTRY_NODES)
            .map(|index| crate::lexicon::dto::SenseGroupV3 {
                id: Uuid::now_v7(),
                name_zh: index.to_string(),
                name_en: index.to_string(),
                name_en_rich: None,
                voice_profile: None,
            })
            .collect();
        assert!(has_code(
            &validate_meanings(&oversized.content, StepSaveIntent::Save),
            V3ValidationIssueCode::ContentLimitExceeded
        ));
    }

    #[test]
    fn rich_text_bodies_use_the_5000_codepoint_limit_not_the_headword_one() {
        let content = |codepoints: usize| -> DraftMeaningsStepContentV3 {
            serde_json::from_value(json!({
                "sense_groups": [],
                "pos": [{
                    "pos_id": Uuid::now_v7(),
                    "grammar_structures": [{
                        "id": Uuid::now_v7(),
                        "variants": [{
                            "id": Uuid::now_v7(),
                            "dialect": "common",
                            "content": {
                                "version": 2,
                                "text": "a".repeat(codepoints),
                                "annotations": []
                            }
                        }]
                    }],
                    "senses": []
                }]
            }))
            .unwrap()
        };
        // 上限跟 lexicon.text_variants.plain_text 的 CHECK 走，词头那条 200 不适用于正文。
        assert!(!has_code(
            &validate_meanings(&content(MAX_HEADWORD_CODEPOINTS + 1), StepSaveIntent::Save),
            V3ValidationIssueCode::ContentLimitExceeded
        ));
        assert!(!has_code(
            &validate_meanings(&content(MAX_RICH_TEXT_CODEPOINTS), StepSaveIntent::Save),
            V3ValidationIssueCode::ContentLimitExceeded
        ));
        assert!(has_code(
            &validate_meanings(&content(MAX_RICH_TEXT_CODEPOINTS + 1), StepSaveIntent::Save),
            V3ValidationIssueCode::ContentLimitExceeded
        ));
    }

    #[test]
    fn sentence_translations_promote_legacy_alias_and_allow_repeated_bands() {
        let sentence_id = Uuid::now_v7();
        let legacy_id = Uuid::now_v7();
        let base = json!({
            "sense_groups": [],
            "pos": [{
                "pos_id": Uuid::now_v7(),
                "grammar_structures": [],
                "senses": [{
                    "id": Uuid::now_v7(),
                    "sub_pos": "",
                    "level": "A1",
                    "depends_on_context": false,
                    "definitions": [],
                    "sentences": [{
                        "id": sentence_id,
                        "level": "A1",
                        "en_text": {
                            "mode": "unified",
                            "common": {
                                "id": Uuid::now_v7(),
                                "origin": "manual",
                                "value": {"version": 2, "text": "Example.", "annotations": []}
                            }
                        },
                        "zh_text_id": legacy_id,
                        "zh_text": {"version": 2, "text": "旧译文", "annotations": []},
                        "links": []
                    }],
                    "relations": []
                }]
            }]
        });
        let mut legacy: DraftMeaningsStepContentV3 = serde_json::from_value(base).unwrap();
        normalize_sentence_translations(&mut legacy);
        let sentence = &legacy.pos[0].senses[0].sentences[0];
        assert_eq!(sentence.zh_translations.len(), 1);
        assert_eq!(sentence.zh_translations[0].id, legacy_id);
        assert_eq!(
            sentence.zh_translations[0].band,
            SentenceTranslationBandV3::DEFAULT
        );

        let sentence = &mut legacy.pos[0].senses[0].sentences[0];
        sentence.zh_translations = vec![
            WordSentenceTranslationV3 {
                id: Uuid::now_v7(),
                band: SentenceTranslationBandV3::AdaptedCreation,
                content: serde_json::from_value(json!({
                    "version": 2, "text": "高", "annotations": []
                }))
                .unwrap(),
                language: None,
            },
            WordSentenceTranslationV3 {
                id: Uuid::now_v7(),
                band: SentenceTranslationBandV3::WordForWord,
                content: serde_json::from_value(json!({
                    "version": 2, "text": "初", "annotations": []
                }))
                .unwrap(),
                language: None,
            },
            WordSentenceTranslationV3 {
                id: Uuid::now_v7(),
                band: SentenceTranslationBandV3::BalancedFluency,
                content: serde_json::from_value(json!({
                    "version": 2, "text": "中", "annotations": []
                }))
                .unwrap(),
                language: None,
            },
        ]
        .into();
        normalize_sentence_translations(&mut legacy);
        let sentence = &legacy.pos[0].senses[0].sentences[0];
        assert_eq!(
            sentence
                .zh_translations
                .iter()
                .map(|translation| translation.band)
                .collect::<Vec<_>>(),
            vec![
                SentenceTranslationBandV3::WordForWord,
                SentenceTranslationBandV3::BalancedFluency,
                SentenceTranslationBandV3::AdaptedCreation,
            ]
        );
        assert_eq!(sentence.zh_text.text(), "中");
        assert!(!has_code(
            &validate_meanings(&legacy, StepSaveIntent::Save),
            V3ValidationIssueCode::SentenceTranslationInvalid
        ));

        let mut duplicate = sentence.zh_translations[0].clone();
        duplicate.id = Uuid::now_v7();
        legacy.pos[0].senses[0].sentences[0]
            .zh_translations
            .push(duplicate);
        assert!(validate_meanings(&legacy, StepSaveIntent::Save).is_empty());
    }

    /// 例句一条译文的请求体；`language` 由调用方决定带不带。
    fn meanings_request_with_translation(language: Option<&str>) -> Value {
        let mut translation = json!({
            "id": Uuid::now_v7(),
            "band": "balanced_fluency",
            "content": {"version": 2, "text": "中阶译文", "annotations": []}
        });
        if let Some(language) = language {
            translation["language"] = json!(language);
        }
        json!({
            "schema_version": 3,
            "base_revision": 1,
            "intent": "save",
            "content": {
                "sense_groups": [],
                "pos": [{
                    "pos_id": Uuid::now_v7(),
                    "grammar_structures": [],
                    "senses": [{
                        "id": Uuid::now_v7(),
                        "sub_pos": "",
                        "level": "A1",
                        "depends_on_context": false,
                        "definitions": [],
                        "sentences": [{
                            "id": Uuid::now_v7(),
                            "level": "A1",
                            "en_text": {
                                "mode": "unified",
                                "common": {
                                    "id": Uuid::now_v7(),
                                    "origin": "manual",
                                    "value": {"version": 2, "text": "Example.", "annotations": []}
                                }
                            },
                            "zh_text_id": Uuid::now_v7(),
                            "zh_text": {"version": 2, "text": "中阶译文", "annotations": []},
                            "zh_translations": [translation],
                            "links": []
                        }],
                        "relations": []
                    }]
                }]
            }
        })
    }

    fn only_translation(content: &DraftMeaningsStepContentV3) -> &WordSentenceTranslationV3 {
        &content.pos[0].senses[0].sentences[0].zh_translations[0]
    }

    #[test]
    fn sentence_translation_language_defaults_to_zh_when_absent() {
        // 部署第 3 步之前的前端不发 language：请求不能被拒，规范化后按汉语处理。
        let mut input: crate::lexicon::dto::SaveMeaningsStepInputV3 =
            decode_v3_meanings_request(meanings_request_with_translation(None))
                .expect("缺省 language 的请求必须能解码");
        assert_eq!(only_translation(&input.content).language, None);
        normalize_sentence_translations(&mut input.content);
        assert_eq!(
            only_translation(&input.content).language,
            Some(TranslationLanguageV3::Zh)
        );

        // 历史 JSONB 同样没有这个字段，读路径靠同一个规范化点补上。
        let mut stored: DraftMeaningsStepContentV3 =
            serde_json::from_value(meanings_request_with_translation(None)["content"].clone())
                .unwrap();
        stored.pos[0].senses[0].sentences[0].zh_translations.clear();
        normalize_sentence_translations(&mut stored);
        assert_eq!(
            only_translation(&stored).language,
            Some(TranslationLanguageV3::Zh),
            "由 zh_text 兜底补出的那条译文也要带语言"
        );
    }

    #[test]
    fn sentence_translation_language_round_trips() {
        let mut input: crate::lexicon::dto::SaveMeaningsStepInputV3 =
            decode_v3_meanings_request(meanings_request_with_translation(Some("zh")))
                .expect("带 language 的请求必须能解码");
        assert_eq!(
            only_translation(&input.content).language,
            Some(TranslationLanguageV3::Zh)
        );
        normalize_sentence_translations(&mut input.content);
        assert_eq!(
            only_translation(&input.content).language,
            Some(TranslationLanguageV3::Zh)
        );
        assert_eq!(
            serde_json::to_value(only_translation(&input.content)).unwrap()["language"],
            json!("zh"),
            "响应与发布快照都靠这一步把语言写出去"
        );

        assert!(
            decode_v3_meanings_request::<crate::lexicon::dto::SaveMeaningsStepInputV3>(
                meanings_request_with_translation(Some("fr"))
            )
            .is_err(),
            "未开放的语言必须在解码时被拒，而不是落库时撞 CHECK"
        );
    }

    #[test]
    fn empty_sentence_translation_blocks_completion_but_not_draft_saves() {
        // 回归：step3 的例句行默认带一条空译文，草稿保存不该被它拦下。
        let content: DraftMeaningsStepContentV3 = serde_json::from_value(json!({
            "sense_groups": [],
            "pos": [{
                "pos_id": Uuid::now_v7(),
                "grammar_structures": [],
                "senses": [{
                    "id": Uuid::now_v7(),
                    "sub_pos": "",
                    "level": "A1",
                    "depends_on_context": false,
                    "definitions": [],
                    "sentences": [{
                        "id": Uuid::now_v7(),
                        "level": "A1",
                        "en_text": {
                            "mode": "unified",
                            "common": {
                                "id": Uuid::now_v7(),
                                "origin": "manual",
                                "value": {"version": 2, "text": "", "annotations": []}
                            }
                        },
                        "zh_text_id": Uuid::now_v7(),
                        "zh_text": {"version": 2, "text": "", "annotations": []},
                        "zh_translations": [{
                            "id": Uuid::now_v7(),
                            "band": "adapted_creation",
                            "content": {"version": 2, "text": "  ", "annotations": []}
                        }],
                        "links": []
                    }],
                    "relations": []
                }]
            }]
        }))
        .unwrap();

        assert!(!has_code(
            &validate_meanings(&content, StepSaveIntent::Save),
            V3ValidationIssueCode::SentenceTranslationRequired
        ));
        assert!(has_code(
            &validate_meanings(&content, StepSaveIntent::Complete),
            V3ValidationIssueCode::SentenceTranslationRequired
        ));
    }

    #[test]
    fn schema_version_shape_and_unknown_integers_fail_with_distinct_codes() {
        for raw in [json!("3"), json!(null), json!(true), json!(3.0)] {
            let error = require_schema_version_3(&json!({"schema_version": raw}))
                .expect_err("non-integer schema version must fail");
            assert_eq!(error.code(), ErrorCode::InvalidRequestBody);
        }
        for raw in [json!(-1), json!(256), json!(1), json!(2), json!(4)] {
            let value = json!({"schema_version": raw});
            let error = require_schema_version_3(&value).expect_err("unknown version must fail");
            assert_eq!(error.code(), ErrorCode::UnsupportedSchemaVersion);
        }
        let error = require_schema_version_3(&json!({}))
            .expect_err("missing schema version must fail strict parsing");
        assert_eq!(error.code(), ErrorCode::InvalidRequestBody);
        require_schema_version_3(&json!({"schema_version": 3})).expect("V3 是唯一受支持的版本");
    }
}

#[cfg(test)]
mod sense_group_voice_tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn meanings_accept_stable_recommendation_sources_without_allowing_legacy_or_unknown_fields() {
        let version = Uuid::now_v7();
        let profile = json!({"voices":[{"voice_id":"sonia","enabled":true,"rate_percent":-27,"version_id":version,"version_name":"局部副本","locale":"en-GB"}],
            "dubbing":{"area":"grammar","uk":{"mode":"local","recommendations":[{"group_id":Uuid::now_v7(),"recommendation_id":Uuid::now_v7(),"voice_id":"sonia","contribution_id":version}]},"us":{"mode":"local"}}});
        let input = json!({"schema_version":3,"base_revision":1,"intent":"save","content":{"sense_groups":[],"pos":[{"pos_id":Uuid::now_v7(),"grammar_structures":[{"id":Uuid::now_v7(),"variants":[{"id":Uuid::now_v7(),"dialect":"common","content":{"version":2,"text":"Hello","annotations":[]},"form_links":[],"voice_profile":profile}]}],"senses":[]}]}});
        let parsed = decode_v3_meanings_request::<crate::lexicon::dto::SaveMeaningsStepInputV3>(
            input.clone(),
        )
        .expect("stable source is writable");
        assert!(validate_meanings(&parsed.content, StepSaveIntent::Save).is_empty());
        let mut unknown = input.clone();
        unknown["content"]["pos"][0]["grammar_structures"][0]["variants"][0]["voice_profile"]["dubbing"]
            ["uk"]["recommendations"][0]["form_id"] = json!(Uuid::now_v7());
        assert!(
            decode_v3_meanings_request::<crate::lexicon::dto::SaveMeaningsStepInputV3>(unknown)
                .is_err()
        );
        let mut legacy = input;
        legacy["content"]["pos"][0]["group_id"] = json!(Uuid::now_v7());
        assert!(
            decode_v3_meanings_request::<crate::lexicon::dto::SaveMeaningsStepInputV3>(legacy)
                .is_err()
        );
    }

    #[test]
    fn explicit_provider_pool_validates_sources_unique_aliases_and_keeps_legacy_versions() {
        let first = Uuid::now_v7();
        let second = Uuid::now_v7();
        let version = |id| json!({"voice_id":"sonia","version_id":id,"version_name":"配置","locale":"en-GB","enabled":true,"rate_percent":-27});
        let raw = json!({"voices":[version(first),version(second)],"dubbing":{"area":"word","uk":{"mode":"local"},"us":{"mode":"local"}}});
        let validate = |value: Value| {
            let profile: VoiceProfileV3 = serde_json::from_value(value).unwrap();
            let mut issues = vec![];
            validate_voice_profile(Some(&profile), first, &mut issues);
            issues
        };
        assert!(!validate(raw.clone()).is_empty());
        let mut pool = raw;
        assert!(!validate(pool.clone()).is_empty());
        pool["voices"] = json!([version(first)]);
        pool["dubbing"]["uk"]["recommendations"] = json!([{"group_id":Uuid::now_v7(),"recommendation_id":Uuid::now_v7(),"voice_id":"sonia","contribution_id":first}]);
        assert!(validate(pool.clone()).is_empty());
        pool["dubbing"]["uk"]["recommendations"][0]["contribution_id"] = json!(second);
        assert!(!validate(pool.clone()).is_empty());
        pool["dubbing"]["uk"]
            .as_object_mut()
            .unwrap()
            .remove("recommendations");
        pool["voices"] = json!([]);
        assert!(validate(pool).is_empty());
    }

    #[test]
    fn multiple_side_sources_share_one_contribution_and_have_bounded_unique_identity() {
        let version = Uuid::now_v7();
        let group = Uuid::now_v7();
        let source = || json!({"group_id":group,"recommendation_id":Uuid::now_v7(),"voice_id":"sonia","contribution_id":version});
        let mut raw = json!({"voices":[{"voice_id":"sonia","locale":"en-GB","version_id":version,"version_name":"cached","enabled":true,"rate_percent":-27}],
            "dubbing":{"area":"word","uk":{"mode":"local","recommendations":[source(),source()]},"us":{"mode":"inherit"}}});
        let valid = |raw: Value| {
            let parsed: VoiceProfileV3 = serde_json::from_value(raw).unwrap();
            let mut issues = vec![];
            validate_voice_profile(Some(&parsed), version, &mut issues);
            issues.is_empty()
        };
        assert!(valid(raw.clone()));
        raw["dubbing"]["uk"]["recommendations"][1] =
            raw["dubbing"]["uk"]["recommendations"][0].clone();
        assert!(!valid(raw.clone()));
        raw["dubbing"]["uk"]["recommendations"] =
            json!((0..2000).map(|_| source()).collect::<Vec<_>>());
        assert!(valid(raw.clone()));
        raw["dubbing"]["uk"]["recommendations"]
            .as_array_mut()
            .unwrap()
            .push(source());
        assert!(!valid(raw.clone()));
        raw["dubbing"]["uk"]["recommendations"] = Value::Null;
        assert!(serde_json::from_value::<VoiceProfileV3>(raw).is_err());
    }

    #[test]
    fn voice_parameters_round_trip_and_validate_without_changing_legacy_defaults() {
        let legacy = json!({"voices":[{"voice_id":"sonia","enabled":true,"rate_percent":0}]});
        let parsed: VoiceProfileV3 = serde_json::from_value(legacy.clone()).unwrap();
        assert_eq!(serde_json::to_value(parsed).unwrap(), legacy);
        let configured = json!({"voices":[{"voice_id":"sonia","enabled":true,"rate_percent":-25,"pitch_semitones":2,"volume_percent":65,"style":"cheerful"}]});
        let profile: VoiceProfileV3 = serde_json::from_value(configured.clone()).unwrap();
        let mut issues = vec![];
        validate_voice_profile(Some(&profile), Uuid::now_v7(), &mut issues);
        assert!(issues.is_empty());
        assert_eq!(serde_json::to_value(profile).unwrap(), configured);
        for (key, value) in [
            ("pitch_semitones", json!(13)),
            ("volume_percent", json!(-1)),
            ("volume_percent", json!(101)),
            ("style", json!(" ")),
            ("style", json!("x".repeat(65))),
        ] {
            let mut bad = configured.clone();
            bad["voices"][0][key] = value;
            let profile = serde_json::from_value(bad).unwrap();
            let mut issues = vec![];
            validate_voice_profile(Some(&profile), Uuid::now_v7(), &mut issues);
            assert!(
                issues
                    .iter()
                    .any(|issue| issue.code == V3ValidationIssueCode::VoiceProfileInvalid.as_str())
            );
        }
    }

    #[test]
    fn named_voice_versions_preserve_legacy_data_and_reject_ambiguous_selection() {
        let version = |id, name, enabled| json!({"version_id": id, "version_name": name, "locale":"en-GB", "voice_id":"sonia", "enabled":enabled, "rate_percent":0});
        let first = Uuid::now_v7();
        let second = Uuid::now_v7();
        let valid = json!({"voices":[version(first,"自然",true),version(second,"慢读",false),{"voice_id":"retired","enabled":true,"rate_percent":0}]});
        let profile: VoiceProfileV3 = serde_json::from_value(valid.clone()).unwrap();
        let mut issues = vec![];
        validate_voice_profile(Some(&profile), first, &mut issues);
        assert!(issues.is_empty());
        assert_eq!(serde_json::to_value(profile).unwrap(), valid);
        for (field, value) in [
            ("version_id", json!(first)),
            ("version_name", json!(" ")),
            ("enabled", json!(true)),
        ] {
            let mut invalid = valid.clone();
            invalid["voices"][1][field] = value;
            let profile = serde_json::from_value(invalid).unwrap();
            let mut issues = vec![];
            validate_voice_profile(Some(&profile), first, &mut issues);
            assert!(!issues.is_empty(), "{field}");
        }
        for field in ["version_id", "version_name", "locale"] {
            let mut invalid = valid.clone();
            invalid["voices"][0][field] = serde_json::Value::Null;
            assert!(
                serde_json::from_value::<VoiceProfileV3>(invalid).is_err(),
                "{field}"
            );
        }
    }

    #[test]
    fn voice_selection_is_unique_per_accent_and_per_supplemental_locale() {
        let version = |locale| json!({"version_id":Uuid::now_v7(),"version_name":"自然","locale":locale,"voice_id":locale,"enabled":true,"rate_percent":0});
        for (locales, valid) in [
            (vec!["en-AU", "en-US", "en-IN", "en-IE"], true),
            (vec!["en-GB", "en-AU"], false),
            (vec!["en-AU", "en-NZ"], false),
            (vec!["en-US", "en-CA"], false),
            (vec!["en-IN", "en-IN"], false),
        ] {
            let profile = serde_json::from_value(
                json!({"voices":locales.iter().map(|locale|version(*locale)).collect::<Vec<_>>()}),
            )
            .unwrap();
            let mut issues = vec![];
            validate_voice_profile(Some(&profile), Uuid::now_v7(), &mut issues);
            assert_eq!(issues.is_empty(), valid, "{locales:?}");
        }
    }

    #[test]
    fn sense_group_voice_validates_text_and_profile() {
        let raw = json!({"sense_groups": [{"id": Uuid::new_v4(), "name_zh": "工作", "name_en": "work", "name_en_rich": {"version": 2, "text": "work", "annotations": [{"type":"emphasis", "start":0,"end":4,"level":"core"}]}, "voice_profile": {"voices":[{"voice_id":"sonia","enabled":true,"rate_percent":0}]}}],"pos":[]});
        let content: DraftMeaningsStepContentV3 = serde_json::from_value(raw.clone()).unwrap();
        assert!(validate_meanings(&content, StepSaveIntent::Save).is_empty());
        for (field, invalid) in [
            ("text", json!("different")),
            (
                "annotations",
                json!([{"type":"emphasis","start":0,"end":100,"level":"core"}]),
            ),
        ] {
            let mut bad = raw.clone();
            bad["sense_groups"][0]["name_en_rich"][field] = invalid;
            let content = serde_json::from_value(bad).unwrap();
            assert!(
                validate_meanings(&content, StepSaveIntent::Save)
                    .iter()
                    .any(|issue| issue.field == "name_en")
            );
        }
        let mut bad = raw;
        bad["sense_groups"][0]["voice_profile"]["voices"][0]["rate_percent"] = json!(1000);
        let content = serde_json::from_value(bad).unwrap();
        assert!(!validate_meanings(&content, StepSaveIntent::Save).is_empty());
    }
}
