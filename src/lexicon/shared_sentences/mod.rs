//! Shared sentence drafts and independent immutable publications.
mod audio;
pub(crate) mod publication;
pub(crate) mod reading;
pub(crate) mod trash;
pub(crate) mod visibility;

use crate::lexicon::sentence_formatting::{self, response as formatting_response};
use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::Response,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use sqlx::{PgConnection, PgPool, Row};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use crate::{
    admin::{AdminAuth, authorization::require_active_admin},
    api::{ApiJson, ApiPath, ApiQuery},
    error::{AppError, ErrorCode},
    lexicon::{
        dto::{
            Dialect, DraftMeaningsStepContentV3, SentenceSourceRangeV1, TextLinkV3,
            WordDefinitionV3, WordSentenceWritableV3,
        },
        normalization::{HEADWORD_NORMALIZATION_VERSION, normalize_headword},
        text_tokenization::tokenize,
    },
    state::AppState,
};

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum SentenceTarget {
    Linked {
        target_entry_id: Uuid,
        target_pos_id: Uuid,
        target_base_form_id: Uuid,
        target_form_id: Uuid,
        target_variant_id: Uuid,
        target_sense_id: Uuid,
        /// 目标变体的方言侧。变体实例 id 随英美结构切换而变，引用按「词形 + 方言侧」重解析
        /// 时需要它；缺省兼容存量条目（退化为宽容匹配）。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schema(nullable = false)]
        target_dialect: Option<Dialect>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schema(nullable = false)]
        target_publication_id: Option<Uuid>,
    },
    /// Historical entry-only association, readable for repair but not writable.
    EntryOnly { target_entry_id: Uuid },
    Pending {
        kind: String,
        headword: String,
        gloss: Option<String>,
    },
}

impl SentenceTarget {
    pub(crate) fn as_text_link(
        &self,
        id: Uuid,
        source_segments: Vec<SentenceSourceRangeV1>,
    ) -> Option<TextLinkV3> {
        if let Self::Linked {
            target_entry_id,
            target_pos_id,
            target_base_form_id,
            target_form_id,
            target_variant_id,
            target_sense_id,
            target_dialect,
            target_publication_id,
        } = self
        {
            Some(TextLinkV3 {
                id,
                source_segments,
                target_word_id: *target_entry_id,
                target_pos_id: *target_pos_id,
                target_base_form_id: *target_base_form_id,
                target_form_id: *target_form_id,
                target_variant_id: *target_variant_id,
                target_sense_id: *target_sense_id,
                target_dialect: *target_dialect,
                target_publication_id: *target_publication_id,
                via_phrase: None,
                target_headword: None,
                target_gloss: None,
            })
        } else {
            None
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SharedSentenceAnnotation {
    pub id: Uuid,
    pub source_dialect: String,
    pub source_segments: Vec<SentenceSourceRangeV1>,
    pub target: SentenceTarget,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SharedSentenceContent {
    pub sentence: WordSentenceWritableV3,
    pub annotations: Vec<SharedSentenceAnnotation>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateSharedSentence {
    /// Stable client-generated UUID makes retries safe.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub source_entry_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub source_sense_id: Option<Uuid>,
    pub content: SharedSentenceContent,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateSharedSentence {
    pub base_revision: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub context_entry_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub context_sense_id: Option<Uuid>,
    pub content: SharedSentenceContent,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SentenceRevision {
    pub base_revision: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SentenceSenseSummary {
    pub id: Uuid,
    pub gloss: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SharedSentenceEntry {
    pub id: Uuid,
    pub headword: String,
    pub kind: String,
    pub senses: Vec<SentenceSenseSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SharedSentence {
    pub id: Uuid,
    pub revision: i64,
    pub lifecycle_revision: i64,
    pub current_publication_id: Option<Uuid>,
    pub withdrawn_at: Option<DateTime<Utc>>,
    pub withdrawn_reason: Option<String>,
    pub view: SentenceView,
    pub content: SharedSentenceContent,
    pub entries: Vec<SharedSentenceEntry>,
    pub created_by: String,
    pub created_by_admin_id: Uuid,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SentenceAssociationStatus {
    Pending,
    EntryOnly,
    Unlinked,
}
#[derive(Debug, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SentenceListSort {
    CreatedAtDesc,
    UpdatedAtDesc,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SentenceView {
    Draft,
    #[default]
    Published,
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct SentenceReadQuery {
    #[serde(default)]
    #[param(inline)]
    pub view: SentenceView,
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct SentenceListQuery {
    /// Only recoverable, never-published drafts. Published view cannot query trash.
    pub trash: Option<bool>,
    #[serde(default)]
    #[param(inline)]
    pub view: SentenceView,
    /// Filter before pagination. Pending and unlinked may overlap.
    #[param(inline)]
    pub association_status: Option<SentenceAssociationStatus>,
    /// Pending annotations matching this entry's current draft forms.
    pub pending_entry_id: Option<Uuid>,
    #[param(inline)]
    pub sort: Option<SentenceListSort>,
    pub q: Option<String>,
    pub level: Option<String>,
    pub created_from: Option<DateTime<Utc>>,
    pub created_to: Option<DateTime<Utc>>,
    pub entry_id: Option<Uuid>,
    pub sense_id: Option<Uuid>,
    pub page: Option<i64>,
    pub page_size: Option<i64>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SharedSentenceList {
    pub items: Vec<SharedSentence>,
    pub total: i64,
}

fn invalid(message: &str) -> AppError {
    AppError::validation(ErrorCode::InvalidRequestBody, "content", message)
}
fn conflict() -> AppError {
    AppError::conflict(
        ErrorCode::RevisionConflict,
        None,
        "例句或引用已变化，请刷新后重试",
    )
}
fn missing() -> AppError {
    AppError::not_found_with_code(ErrorCode::SentenceNotFound, "例句不存在或已删除")
}

// Positions are Unicode code points, matching the existing voice editor.
fn validate(content: &SharedSentenceContent) -> Result<(), AppError> {
    let sentence = &content.sentence;
    let mut issues = Vec::new();
    crate::lexicon::v3_contract::validate_english_text_limits(&sentence.en_text, &mut issues);
    if !issues.is_empty() {
        return Err(invalid("英文语音或富文本设置无效"));
    }
    if !crate::cefr::LEVELS.contains(&sentence.level.as_str()) {
        return Err(invalid("请选择例句等级"));
    }
    if !sentence.links.is_empty() {
        return Err(invalid("请通过句内标注关联具体词条"));
    }
    if sentence.zh_translations.is_empty() || sentence.zh_translations.len() > 2000 {
        return Err(invalid("至少填写一条译文"));
    }
    let mut ids = std::collections::HashSet::new();
    for translation in &sentence.zh_translations {
        if !ids.insert(translation.id)
            || translation.content.text().trim().is_empty()
            || translation.content.text().chars().count() > 10000
        {
            return Err(invalid("译文不能为空或重复"));
        }
        let rich: crate::lexicon::dto::RichText = serde_json::from_value(
            serde_json::to_value(&translation.content).map_err(AppError::internal)?,
        )
        .map_err(AppError::internal)?;
        if !crate::lexicon::rich_text::is_valid(&rich) {
            return Err(invalid("译文标注无效"));
        }
    }
    if !sentence.zh_translations.iter().any(|t| {
        t.id == sentence.zh_text_id
            && serde_json::to_value(&t.content).ok() == serde_json::to_value(&sentence.zh_text).ok()
    }) {
        return Err(invalid("译文主项不一致"));
    }
    let english = serde_json::to_value(&sentence.en_text).map_err(AppError::internal)?;
    let mut variants = std::collections::HashMap::new();
    for dialect in ["common", "uk", "us"] {
        let slot = &english[dialect];
        let variant = if dialect == "common" {
            slot
        } else {
            &slot["variant"]
        };
        if let Some(text) = variant["value"]["text"].as_str() {
            if text.trim().is_empty() || text.chars().count() > 10000 {
                return Err(invalid("英文例句不能为空或过长"));
            }
            let rich: crate::lexicon::dto::RichText =
                serde_json::from_value(variant["value"].clone())
                    .map_err(|_| invalid("英文格式无效"))?;
            if !crate::lexicon::rich_text::is_valid(&rich) {
                return Err(invalid("英文标注无效"));
            }
            if variant["text_links"]
                .as_array()
                .is_some_and(|v| !v.is_empty())
            {
                return Err(invalid("请通过句内标注关联具体词条"));
            }
            variants.insert(dialect, text.chars().collect::<Vec<_>>());
        }
    }
    if variants.is_empty() || content.annotations.len() > 100 {
        return Err(invalid("例句或标注数量无效"));
    }
    ids.clear();
    let mut occupied = std::collections::HashSet::new();
    for a in &content.annotations {
        if !ids.insert(a.id) || a.source_segments.is_empty() || a.source_segments.len() > 20 {
            return Err(invalid("标注 ID 或片段无效"));
        }
        let text = variants
            .get(a.source_dialect.as_str())
            .ok_or_else(|| invalid("标注方言不存在"))?;
        let mut previous_end = 0;
        for segment in &a.source_segments {
            let start = segment.start;
            let end = segment.end;
            if start < previous_end
                || start >= end
                || end > text.len()
                || text[start..end].iter().collect::<String>() != segment.surface
            {
                return Err(invalid("标注位置与例句不一致，请重新选择"));
            }
            for offset in start..end {
                if !occupied.insert((a.source_dialect.as_str(), offset)) {
                    return Err(invalid("句内标注不能重叠"));
                }
            }
            previous_end = end;
        }
        let literal = selected_literal(&text.iter().collect::<String>(), &a.source_segments)?;
        if let SentenceTarget::Pending {
            kind,
            headword,
            gloss,
        } = &a.target
            && (!["word", "phrase"].contains(&kind.as_str())
                || headword.chars().count() > 200
                || normalize_headword(headword).map(|value| value.key).ok() != Some(literal)
                || gloss.as_ref().is_some_and(|s| s.chars().count() > 2000))
        {
            return Err(invalid("待关联词条信息无效"));
        }
    }
    Ok(())
}

async fn writable_entry(
    conn: &mut PgConnection,
    id: Uuid,
    authorization: &crate::admin::permissions::AdminAuthorization,
) -> Result<(), AppError> {
    let row = sqlx::query(
        "SELECT created_by_admin_id,archived_at FROM lexicon.entries WHERE id=$1 FOR SHARE",
    )
    .bind(id)
    .fetch_optional(&mut *conn)
    .await
    .map_err(AppError::internal)?
    .ok_or_else(|| AppError::not_found("词条不存在"))?;
    authorization.require_any_owned_action(
        &["words.edit", "words.associate"],
        row.get("created_by_admin_id"),
    )?;
    if row.get::<Option<DateTime<Utc>>, _>("archived_at").is_some() {
        return Err(AppError::conflict(
            ErrorCode::EntryArchived,
            None,
            "词条已归档",
        ));
    }
    Ok(())
}

async fn lock_targets(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    content: Option<&SharedSentenceContent>,
    source: Option<Uuid>,
    sentence_id: Option<Uuid>,
) -> Result<(), AppError> {
    let mut ids: Vec<Uuid> = content
        .into_iter()
        .flat_map(|c| &c.annotations)
        .filter_map(|a| match a.target {
            SentenceTarget::Linked {
                target_entry_id, ..
            } => Some(target_entry_id),
            _ => None,
        })
        .chain(source)
        .collect();
    if let Some(content) = content {
        ids.extend(
            crate::lexicon::v3_contract::english_text_variants(&content.sentence.en_text)
                .into_iter()
                .flat_map(|variant| variant.reading_links.iter().map(|link| link.target_word_id)),
        );
    }
    let required = ids.clone();
    if let Some(id) = sentence_id {
        ids.extend(sqlx::query_scalar::<_,Uuid>("SELECT target_entry_id FROM lexicon.shared_sentence_annotations WHERE sentence_id=$1 AND target_entry_id IS NOT NULL UNION SELECT a.target_entry_id FROM lexicon.shared_sentence_publication_annotations a JOIN lexicon.shared_sentences s ON s.current_publication_id=a.publication_id WHERE s.id=$1 AND a.target_entry_id IS NOT NULL").bind(id).fetch_all(&mut **tx).await.map_err(AppError::internal)?);
    }
    ids.sort_unstable();
    ids.dedup();
    crate::lexicon::repository::LexiconRepository::lock_surface_contexts(tx, &ids)
        .await
        .map_err(|error| match error {
            crate::lexicon::repository::LexiconRepositoryError::SurfaceContextBusy => {
                AppError::conflict(
                    ErrorCode::ReferenceConflict,
                    None,
                    "词条正在被修改，请稍后重试",
                )
            }
            other => AppError::internal(other),
        })?;
    let rows: Vec<(Uuid, Option<DateTime<Utc>>)> = sqlx::query_as(
        "SELECT id,archived_at FROM lexicon.entries WHERE id=ANY($1) ORDER BY id FOR SHARE",
    )
    .bind(&ids)
    .fetch_all(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    if required.iter().any(|id| {
        !rows
            .iter()
            .any(|(row_id, archived)| row_id == id && archived.is_none())
    }) {
        return Err(invalid("关联词条不存在或已归档"));
    }
    Ok(())
}

async fn annotations(
    conn: &mut PgConnection,
    id: Uuid,
    content: &SharedSentenceContent,
) -> Result<(), AppError> {
    for a in &content.annotations {
        let (target, kind, headword, normalized, gloss) = match &a.target {
            SentenceTarget::Linked {
                target_entry_id, ..
            }
            | SentenceTarget::EntryOnly { target_entry_id } => {
                (Some(*target_entry_id), None, None, None, None)
            }
            SentenceTarget::Pending {
                kind,
                headword,
                gloss,
            } => (
                None,
                Some(kind.clone()),
                Some(headword.clone()),
                Some(
                    normalize_headword(headword)
                        .map_err(|_| invalid("待关联词面无效"))?
                        .key,
                ),
                gloss.clone(),
            ),
        };
        sqlx::query("INSERT INTO lexicon.shared_sentence_annotations(sentence_id,id,source_dialect,source_segments,target_entry_id,pending_kind,pending_headword,pending_normalized,pending_gloss,target_sense_id,target_ref) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)")
            .bind(id).bind(a.id).bind(&a.source_dialect).bind(serde_json::to_value(&a.source_segments).map_err(AppError::internal)?)
            .bind(target).bind(kind).bind(headword).bind(normalized).bind(gloss)
            .bind(a.target.as_text_link(a.id,vec![]).map(|l|l.target_sense_id))
            .bind(if matches!(a.target,SentenceTarget::Linked{..}) {Some(serde_json::to_value(&a.target).map_err(AppError::internal)?)} else {None}).execute(&mut *conn).await.map_err(AppError::internal)?;
    }
    Ok(())
}

async fn read(pool: &PgPool, id: Uuid) -> Result<SharedSentence, AppError> {
    let mut snapshot = pool.begin().await.map_err(AppError::internal)?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *snapshot)
        .await
        .map_err(AppError::internal)?;
    read_on(&mut snapshot, id).await
}

pub(crate) async fn read_on(
    snapshot: &mut PgConnection,
    id: Uuid,
) -> Result<SharedSentence, AppError> {
    read_on_with_trash(snapshot, id, false).await
}

async fn read_on_with_trash(
    snapshot: &mut PgConnection,
    id: Uuid,
    trash: bool,
) -> Result<SharedSentence, AppError> {
    let row = sqlx::query("SELECT s.*,a.display_name AS created_by FROM lexicon.shared_sentences s JOIN admins a ON a.id=s.created_by_admin_id WHERE s.id=$1 AND (($2 AND s.in_trash) OR (NOT $2 AND s.deleted_at IS NULL))")
        .bind(id).bind(trash).fetch_optional(&mut *snapshot).await.map_err(AppError::internal)?.ok_or_else(missing)?;
    let ann = sqlx::query("SELECT * FROM lexicon.shared_sentence_annotations WHERE sentence_id=$1 ORDER BY source_dialect, source_segments->0->>'start',id").bind(id).fetch_all(&mut *snapshot).await.map_err(AppError::internal)?;
    let annotations = ann
        .into_iter()
        .map(|a| {
            let target =
                if let Some(reference) = a.get::<Option<serde_json::Value>, _>("target_ref") {
                    serde_json::from_value(reference).map_err(AppError::internal)?
                } else if let Some(target_entry_id) = a.get::<Option<Uuid>, _>("target_entry_id") {
                    SentenceTarget::EntryOnly { target_entry_id }
                } else {
                    SentenceTarget::Pending {
                        kind: a.get("pending_kind"),
                        headword: a.get("pending_headword"),
                        gloss: a.get("pending_gloss"),
                    }
                };
            Ok(SharedSentenceAnnotation {
                id: a.get("id"),
                source_dialect: a.get("source_dialect"),
                source_segments: serde_json::from_value(a.get("source_segments"))
                    .map_err(AppError::internal)?,
                target,
            })
        })
        .collect::<Result<Vec<_>, AppError>>()?;
    let mut stored: serde_json::Value = row.get("content");
    crate::lexicon::voice_versions::project_stored_dubbing(&mut stored);
    let content = SharedSentenceContent {
        sentence: serde_json::from_value(stored).map_err(AppError::internal)?,
        annotations,
    };
    let entries = reading::summaries(snapshot, &content).await?;
    Ok(SharedSentence {
        id,
        revision: row.get("revision"),
        lifecycle_revision: row.get("lifecycle_revision"),
        current_publication_id: row.get("current_publication_id"),
        withdrawn_at: row.get("withdrawn_at"),
        withdrawn_reason: row.get("withdrawn_reason"),
        view: SentenceView::Draft,
        content,
        entries,
        created_by: row.get("created_by"),
        created_by_admin_id: row.get("created_by_admin_id"),
        created_at: row.get("created_at"),
        updated_at: row.get("updated_at"),
    })
}

async fn lock(conn: &mut PgConnection, id: Uuid, revision: i64) -> Result<(), AppError> {
    let current: Option<i64> = sqlx::query_scalar("SELECT revision FROM lexicon.shared_sentences WHERE id=$1 AND deleted_at IS NULL FOR UPDATE").bind(id).fetch_optional(conn).await.map_err(AppError::internal)?;
    if current.ok_or_else(missing)? != revision {
        return Err(conflict());
    }
    Ok(())
}
async fn writable_sentence(
    conn: &mut PgConnection,
    id: Uuid,
    authorization: &crate::admin::permissions::AdminAuthorization,
    deleting: bool,
) -> Result<(), AppError> {
    let row = sqlx::query("SELECT created_by_admin_id,current_publication_id FROM lexicon.shared_sentences WHERE id=$1 AND deleted_at IS NULL FOR UPDATE")
        .bind(id).fetch_optional(conn).await.map_err(AppError::internal)?.ok_or_else(missing)?;
    let published = row
        .get::<Option<Uuid>, _>("current_publication_id")
        .is_some();
    if deleting {
        if !authorization.is_super_admin {
            return Err(AppError::forbidden(
                ErrorCode::Forbidden,
                "仅超管可以永久删除例句",
            ));
        }
    } else {
        authorization.require_any_owned_action(
            &["sentences.edit", "sentences.associate"],
            row.get("created_by_admin_id"),
        )?;
    }
    if deleting && published {
        return Err(AppError::conflict(
            ErrorCode::ReferenceConflict,
            None,
            "已有发布历史的例句不能删除，请使用全局下架",
        ));
    }
    Ok(())
}

pub(crate) async fn replace_dubbing_audio(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    actor: Uuid,
    id: Uuid,
    revision: i64,
    value: &serde_json::Value,
) -> Result<(), AppError> {
    let authorization = crate::admin::permissions::lock(tx, actor).await?;
    lock(tx, id, revision).await?;
    let row =
        sqlx::query("SELECT content,created_by_admin_id FROM lexicon.shared_sentences WHERE id=$1")
            .bind(id)
            .fetch_one(&mut **tx)
            .await
            .map_err(AppError::internal)?;
    authorization.require_owned_action("sentences.edit", row.get("created_by_admin_id"))?;
    let before: serde_json::Value =
        crate::lexicon::voice_versions::stored_dubbing(row.get("content"));
    crate::speech::audio_updates::ensure_audio_only(&before["en_text"], value)?;
    crate::cefr::authorize_pre_a1_edit(tx, true, crate::cefr::contains_pre_a1(&before)).await?;
    let mut text: crate::lexicon::dto::EnglishTextV3 =
        serde_json::from_value(value.clone()).map_err(AppError::internal)?;
    audio::validate_assets(tx, actor, id, &mut text).await?;
    sqlx::query(
        "UPDATE lexicon.shared_sentences SET content=jsonb_set(content,'{en_text}',$2) WHERE id=$1",
    )
    .bind(id)
    .bind(value)
    .execute(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    bump(tx, id).await?;
    audio::replace_draft(tx, id, &text).await
}

async fn bump(conn: &mut PgConnection, id: Uuid) -> Result<(), AppError> {
    sqlx::query(
        "UPDATE lexicon.shared_sentences SET revision=revision+1,updated_at=now() WHERE id=$1",
    )
    .bind(id)
    .execute(conn)
    .await
    .map_err(AppError::internal)?;
    Ok(())
}

/// 公开视图允许 sentences.read_published 或 sentences.access；draft 视图仅允许 sentences.access。
#[utoipa::path(get,path="/api/v1/admin/lexicon/sentences",tag="admin-lexicon",security(("bearer_auth"=[])),params(SentenceListQuery,("X-TSZ-Voice-Models"=Option<String>,Header,description="v1 支持已验证模型；旧读取隐藏模型配置并保护旧写"),("X-TSZ-Voice-Versions"=Option<String>,Header,description="v1 返回命名版本；v2 另返回正式音频引用；v3 支持分组继承；v4 支持显式官方 ID 局部池与推荐来源；v5 支持多选推荐来源。与 X-TSZ-Voice-Locales:v1 组合支持原生英语地区及补充音频；旧客户端读取兼容视图并拒绝有损保存。 v5 为旧整份多选推荐模型；v6 使用逐侧继承/独立、推荐来源数组、发音来源及归属；旧客户端读取兼容视图并保护旧写。",example="v1"),("X-TSZ-Sentence-Formatting"=Option<String>,Header,description="v1 返回完整句子格式；缺省或未知值隐藏新增格式，并保护旧保存。",example="v1")),responses((status=200,body=SharedSentenceList),(status=400,description="查询参数无效"),(status=401,description="未登录"),(status=403,description="管理员不可用或无权编辑目标词条")))]
pub async fn list(
    State(state): State<AppState>,
    auth: AdminAuth,
    headers: HeaderMap,
    ApiQuery(q): ApiQuery<SentenceListQuery>,
) -> Result<Response, AppError> {
    let authorization = crate::admin::permissions::load(&state, &auth).await?;
    if q.view != SentenceView::Published || !authorization.has("sentences.read_published") {
        authorization.require("sentences.access")?;
    }
    if q.trash == Some(true) {
        authorization.require("sentences.access")?;
        if q.view == SentenceView::Published {
            return Err(invalid("垃圾桶只支持草稿视图"));
        }
    }
    let page = q.page.unwrap_or(1);
    let size = q.page_size.unwrap_or(10);
    if (q.sense_id.is_some() && q.entry_id.is_none())
        || (q.pending_entry_id.is_some() && (q.entry_id.is_some() || q.sense_id.is_some()))
        || !(1..=100000).contains(&page)
        || !(1..=50).contains(&size)
        || q.q.as_ref().is_some_and(|s| s.chars().count() > 200)
        || q.created_from.zip(q.created_to).is_some_and(|(a, b)| a > b)
    {
        return Err(AppError::validation(
            ErrorCode::InvalidQuery,
            "query",
            "分页或查询参数无效",
        ));
    }
    if q.view == SentenceView::Published {
        return formatting_response(
            &headers,
            StatusCode::OK,
            reading::published_list(&state.pool, &q).await?,
        );
    }
    let mut snapshot = state.pool.begin().await.map_err(AppError::internal)?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *snapshot)
        .await
        .map_err(AppError::internal)?;
    let association_status = q.association_status.map(|status| match status {
        SentenceAssociationStatus::Pending => "pending",
        SentenceAssociationStatus::EntryOnly => "entry_only",
        SentenceAssociationStatus::Unlinked => "unlinked",
    });
    let pending_forms = if let Some(entry) = q.pending_entry_id {
        let targets = target_forms(&mut snapshot, Some(entry), Some(entry), None).await?;
        let target = targets
            .items
            .first()
            .ok_or_else(|| invalid("目标词条不存在、已归档或没有可匹配词形"))?;
        let forms = target.surfaces.iter().map(|surface| {
            Ok(serde_json::json!({
                "kind": target.kind,
                "normalized": normalize_headword(&surface.surface).map_err(|_| invalid("目标词形无效"))?.key,
                "dialect": surface.dialect,
            }))
        }).collect::<Result<Vec<_>, AppError>>()?;
        Some(serde_json::Value::Array(forms))
    } else {
        None
    };
    macro_rules! sentence_filter { () => { r#" FROM lexicon.shared_sentences s JOIN admins creator ON creator.id=s.created_by_admin_id
        WHERE (($9::boolean AND s.in_trash) OR (NOT $9 AND s.deleted_at IS NULL))
        AND ($1::text IS NULL OR s.id::text ILIKE '%'||$1||'%' OR s.content::text ILIKE '%'||$1||'%' OR creator.display_name ILIKE '%'||$1||'%')
        AND ($2::text IS NULL OR s.content->>'level'=$2)
        AND ($3::timestamptz IS NULL OR s.created_at >= $3) AND ($4::timestamptz IS NULL OR s.created_at <= $4)
        AND ($5::uuid IS NULL OR EXISTS(SELECT 1 FROM lexicon.shared_sentence_annotations a WHERE a.sentence_id=s.id AND a.target_entry_id=$5 AND a.target_sense_id IS NOT NULL AND ($6::uuid IS NULL OR a.target_sense_id=$6) AND NOT EXISTS(SELECT 1 FROM lexicon.shared_sentence_draft_hides h WHERE h.entry_id=a.target_entry_id AND h.sense_id=a.target_sense_id AND h.sentence_id=s.id)))
        AND ($7::text IS NULL
          OR ($7='pending' AND EXISTS(SELECT 1 FROM lexicon.shared_sentence_annotations a WHERE a.sentence_id=s.id AND a.pending_kind IS NOT NULL))
          OR ($7='entry_only' AND EXISTS(SELECT 1 FROM lexicon.shared_sentence_annotations a WHERE a.sentence_id=s.id AND a.target_entry_id IS NOT NULL AND a.target_sense_id IS NULL))
          OR ($7='unlinked' AND NOT EXISTS(SELECT 1 FROM lexicon.shared_sentence_annotations a WHERE a.sentence_id=s.id AND a.target_entry_id IS NOT NULL)))
        AND ($8::jsonb IS NULL OR EXISTS(
          SELECT 1 FROM lexicon.shared_sentence_annotations a
          JOIN jsonb_to_recordset($8) AS f(kind text, normalized text, dialect text)
            ON a.pending_kind=f.kind AND a.pending_normalized=f.normalized
            AND (a.source_dialect='common' OR a.source_dialect=f.dialect)
          WHERE a.sentence_id=s.id))"# }; }
    let total: i64 = sqlx::query_scalar(concat!("SELECT count(*) ", sentence_filter!()))
        .bind(&q.q)
        .bind(&q.level)
        .bind(q.created_from)
        .bind(q.created_to)
        .bind(q.entry_id)
        .bind(q.sense_id)
        .bind(association_status)
        .bind(&pending_forms)
        .bind(q.trash.unwrap_or(false))
        .fetch_one(&mut *snapshot)
        .await
        .map_err(AppError::internal)?;
    let ids: Vec<Uuid> = sqlx::query_scalar(concat!(
        "SELECT s.id ",
        sentence_filter!(),
        " ORDER BY CASE WHEN $10 THEN s.updated_at ELSE s.created_at END DESC,s.id LIMIT $11 OFFSET $12"
    ))
    .bind(&q.q)
    .bind(&q.level)
    .bind(q.created_from)
    .bind(q.created_to)
    .bind(q.entry_id)
    .bind(q.sense_id)
        .bind(association_status)
        .bind(&pending_forms)
    .bind(q.trash.unwrap_or(false))
    .bind(matches!(q.sort, Some(SentenceListSort::UpdatedAtDesc)))
    .bind(size)
    .bind((page - 1) * size)
    .fetch_all(&mut *snapshot)
    .await
    .map_err(AppError::internal)?;
    let mut items = Vec::new();
    for id in ids {
        match read_on_with_trash(&mut snapshot, id, q.trash.unwrap_or(false)).await {
            Ok(item) => items.push(item),
            Err(e) => return Err(e),
        }
    }
    formatting_response(
        &headers,
        StatusCode::OK,
        SharedSentenceList { items, total },
    )
}

/// 公开只读权限只返回当前公开快照；撤回内容和草稿不可访问。
#[utoipa::path(get,path="/api/v1/admin/lexicon/sentences/{id}",tag="admin-lexicon",security(("bearer_auth"=[])),params(("id"=Uuid,Path),SentenceReadQuery,("X-TSZ-Voice-Models"=Option<String>,Header,description="v1 支持已验证模型；旧读取隐藏模型配置并保护旧写"),("X-TSZ-Voice-Versions"=Option<String>,Header,description="v1 返回命名版本；v2 另返回正式音频引用；v3 支持分组继承；v4 支持显式官方 ID 局部池与推荐来源；v5 支持多选推荐来源。与 X-TSZ-Voice-Locales:v1 组合支持原生英语地区及补充音频；旧客户端读取兼容视图并拒绝有损保存。 v5 为旧整份多选推荐模型；v6 使用逐侧继承/独立、推荐来源数组、发音来源及归属；旧客户端读取兼容视图并保护旧写。",example="v1"),("X-TSZ-Sentence-Formatting"=Option<String>,Header,description="v1 返回完整句子格式；缺省或未知值隐藏新增格式，并保护旧保存。",example="v1")),responses((status=200,body=SharedSentence),(status=400,description="内容或目标无效"),(status=401,description="未登录"),(status=403,description="管理员不可用或无权编辑目标词条"),(status=404,description="例句或词条不存在"),(status=409,description="版本或幂等冲突"),(status=422,description="请求结构无效")))]
pub async fn get(
    State(state): State<AppState>,
    auth: AdminAuth,
    headers: HeaderMap,
    ApiPath(id): ApiPath<Uuid>,
    ApiQuery(q): ApiQuery<SentenceReadQuery>,
) -> Result<Response, AppError> {
    let authorization = crate::admin::permissions::load(&state, &auth).await?;
    if q.view != SentenceView::Published || !authorization.has("sentences.read_published") {
        authorization.require("sentences.access")?;
    }
    let mut snapshot = state.pool.begin().await.map_err(AppError::internal)?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *snapshot)
        .await
        .map_err(AppError::internal)?;
    formatting_response(
        &headers,
        StatusCode::OK,
        match q.view {
            SentenceView::Draft => read_on(&mut snapshot, id).await?,
            SentenceView::Published => reading::published_on(&mut snapshot, id).await?,
        },
    )
}

#[utoipa::path(post,path="/api/v1/admin/lexicon/sentences",tag="admin-lexicon",security(("bearer_auth"=[])),request_body=CreateSharedSentence,params(("x-tsz-next-pre-a1"=Option<String>,Header,description="v1 required for writing or replacing Pre-A1 material."),("X-TSZ-Voice-Models"=Option<String>,Header,description="v1 支持已验证模型；旧读取隐藏模型配置并保护旧写"),("X-TSZ-Voice-Versions"=Option<String>,Header,description="v1 返回命名版本；v2 另返回正式音频引用；v3 支持分组继承；v4 支持显式官方 ID 局部池与推荐来源；v5 支持多选推荐来源。与 X-TSZ-Voice-Locales:v1 组合支持原生英语地区及补充音频；旧客户端读取兼容视图并拒绝有损保存。 v5 为旧整份多选推荐模型；v6 使用逐侧继承/独立、推荐来源数组、发音来源及归属；旧客户端读取兼容视图并保护旧写。",example="v1"),("X-TSZ-Sentence-Formatting"=Option<String>,Header,description="v1 返回完整句子格式；缺省或未知值隐藏新增格式，并保护旧保存。",example="v1")),responses((status=200,body=SharedSentence),(status=400,description="内容或目标无效"),(status=401,description="未登录"),(status=403,description="管理员不可用或无权编辑目标词条"),(status=404,description="例句或词条不存在"),(status=409,description="版本或幂等冲突"),(status=422,description="请求结构无效")))]
pub async fn create(
    State(state): State<AppState>,
    auth: AdminAuth,
    headers: HeaderMap,
    ApiJson(mut input): ApiJson<CreateSharedSentence>,
) -> Result<Response, AppError> {
    let admin = require_active_admin(&state, &auth).await?;
    if input.source_entry_id.is_some() != input.source_sense_id.is_some() {
        return Err(invalid("来源词条与词义必须同时提供"));
    }
    let mut initial = serde_json::to_value(&input.content).map_err(AppError::internal)?;
    crate::lexicon::voice_versions::preserve_legacy_dubbing(
        &serde_json::Value::Null,
        &mut initial,
    )?;
    validate(&input.content)?;
    if crate::lexicon::voice_versions::unsupported_dubbing(
        &headers,
        &serde_json::to_value(&input.content).map_err(AppError::internal)?,
    ) {
        return Err(invalid(crate::lexicon::voice_versions::UPGRADE_MESSAGE));
    }
    if !crate::lexicon::voice_versions::models_supported(&headers)
        && crate::lexicon::voice_versions::contains_models(
            &serde_json::to_value(&input.content).map_err(AppError::internal)?,
        )
    {
        return Err(invalid(crate::lexicon::voice_versions::UPGRADE_MESSAGE));
    }
    if !crate::lexicon::voice_versions::extended_supported(&headers)
        && crate::lexicon::voice_versions::contains_extended(
            &serde_json::to_value(&input.content).map_err(AppError::internal)?,
        )
    {
        return Err(invalid(crate::lexicon::voice_versions::UPGRADE_MESSAGE));
    }
    crate::speech::dubbing::ensure_direct_phonemes_preserved(
        &serde_json::json!({}),
        &serde_json::to_value(&input.content).map_err(AppError::internal)?,
    )?;
    let id = input.content.sentence.id;
    let payload = {
        use sha2::{Digest, Sha256};
        Sha256::digest(serde_json::to_vec(&input).map_err(AppError::internal)?)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    };
    let mut tx = state.pool.begin().await.map_err(AppError::internal)?;
    let authorization = crate::admin::permissions::lock(&mut tx, admin.id).await?;
    authorization.require("sentences.create")?;
    crate::cefr::authorize_pre_a1_edit(
        &mut tx,
        crate::cefr::supports_pre_a1(&headers),
        input.content.sentence.level == "Pre-A1",
    )
    .await?;
    lock_targets(&mut tx, Some(&input.content), input.source_entry_id, None).await?;
    if let Some(source) = input.source_entry_id {
        writable_entry(&mut tx, source, &authorization).await?;
    }
    audio::normalize(&mut tx, admin.id, id, &mut input.content.sentence.en_text).await?;
    validate_targets(
        &mut tx,
        &input.content,
        input.source_entry_id,
        input.source_sense_id,
    )
    .await?;
    let inserted=sqlx::query("INSERT INTO lexicon.shared_sentences(id,content,create_digest,source_entry_id,created_by_admin_id) VALUES($1,$2,$3,$4,$5) ON CONFLICT(id) DO NOTHING")
        .bind(id).bind(serde_json::to_value(&input.content.sentence).map_err(AppError::internal)?).bind(&payload).bind(input.source_entry_id).bind(auth.subject).execute(&mut *tx).await.map_err(AppError::internal)?.rows_affected();
    if inserted == 0 {
        let original=sqlx::query("SELECT create_digest,created_by_admin_id,deleted_at FROM lexicon.shared_sentences WHERE id=$1 FOR UPDATE").bind(id).fetch_one(&mut *tx).await.map_err(AppError::internal)?;
        if original.get::<String, _>("create_digest") != payload
            || original.get::<Uuid, _>("created_by_admin_id") != auth.subject
        {
            return Err(AppError::conflict(
                ErrorCode::IdempotencyConflict,
                None,
                "此创建 ID 已用于其他内容",
            ));
        }
        if original
            .get::<Option<DateTime<Utc>>, _>("deleted_at")
            .is_some()
        {
            return Err(missing());
        }
    } else {
        annotations(&mut tx, id, &input.content).await?;
        audio::replace_draft(&mut tx, id, &input.content.sentence.en_text).await?;
    }
    tx.commit().await.map_err(AppError::internal)?;
    formatting_response(&headers, StatusCode::OK, read(&state.pool, id).await?)
}

#[utoipa::path(put,path="/api/v1/admin/lexicon/sentences/{id}",tag="admin-lexicon",security(("bearer_auth"=[])),params(("x-tsz-next-pre-a1"=Option<String>,Header,description="v1 required for writing or replacing Pre-A1 material."),("id"=Uuid,Path),("X-TSZ-Voice-Models"=Option<String>,Header,description="v1 支持已验证模型；旧读取隐藏模型配置并保护旧写"),("X-TSZ-Voice-Versions"=Option<String>,Header,description="v1 返回命名版本；v2 另返回正式音频引用；v3 支持分组继承；v4 支持显式官方 ID 局部池与推荐来源；v5 支持多选推荐来源。与 X-TSZ-Voice-Locales:v1 组合支持原生英语地区及补充音频；旧客户端读取兼容视图并拒绝有损保存。 v5 为旧整份多选推荐模型；v6 使用逐侧继承/独立、推荐来源数组、发音来源及归属；旧客户端读取兼容视图并保护旧写。",example="v1"),("X-TSZ-Sentence-Formatting"=Option<String>,Header,description="v1 返回完整句子格式；缺省或未知值隐藏新增格式，并保护旧保存。",example="v1")),request_body=UpdateSharedSentence,responses((status=200,body=SharedSentence),(status=400,description="内容或目标无效"),(status=401,description="未登录"),(status=403,description="管理员不可用或无权编辑目标词条"),(status=404,description="例句或词条不存在"),(status=409,description="版本或幂等冲突"),(status=422,description="请求结构无效")))]
pub async fn update(
    State(state): State<AppState>,
    auth: AdminAuth,
    headers: HeaderMap,
    ApiPath(id): ApiPath<Uuid>,
    ApiJson(mut input): ApiJson<UpdateSharedSentence>,
) -> Result<Response, AppError> {
    let admin = require_active_admin(&state, &auth).await?;
    validate(&input.content)?;
    if crate::lexicon::voice_versions::unsupported_dubbing(
        &headers,
        &serde_json::to_value(&input.content).map_err(AppError::internal)?,
    ) {
        return Err(invalid(crate::lexicon::voice_versions::UPGRADE_MESSAGE));
    }
    if !crate::lexicon::voice_versions::models_supported(&headers)
        && crate::lexicon::voice_versions::contains_models(
            &serde_json::to_value(&input.content).map_err(AppError::internal)?,
        )
    {
        return Err(invalid(crate::lexicon::voice_versions::UPGRADE_MESSAGE));
    }
    if !crate::lexicon::voice_versions::extended_supported(&headers)
        && crate::lexicon::voice_versions::contains_extended(
            &serde_json::to_value(&input.content).map_err(AppError::internal)?,
        )
    {
        return Err(invalid(crate::lexicon::voice_versions::UPGRADE_MESSAGE));
    }
    if input.context_entry_id.is_some() != input.context_sense_id.is_some() {
        return Err(invalid("当前词条与词义必须同时提供"));
    }
    if id != input.content.sentence.id {
        return Err(invalid("例句 ID 不可更改"));
    }
    let mut tx = state.pool.begin().await.map_err(AppError::internal)?;
    let authorization = crate::admin::permissions::lock(&mut tx, admin.id).await?;
    lock_targets(
        &mut tx,
        Some(&input.content),
        input.context_entry_id,
        Some(id),
    )
    .await?;
    if let Some(context) = input.context_entry_id {
        writable_entry(&mut tx, context, &authorization).await?;
    }
    writable_sentence(&mut tx, id, &authorization, false).await?;
    validate_targets(
        &mut tx,
        &input.content,
        input.context_entry_id,
        input.context_sense_id,
    )
    .await?;
    lock(&mut tx, id, input.base_revision).await?;
    let current = read_on(&mut tx, id).await?;
    crate::cefr::authorize_pre_a1_edit(
        &mut tx,
        crate::cefr::supports_pre_a1(&headers),
        current.content.sentence.level == "Pre-A1" || input.content.sentence.level == "Pre-A1",
    )
    .await?;
    crate::speech::dubbing::ensure_direct_phonemes_preserved(
        &serde_json::to_value(&current.content).map_err(AppError::internal)?,
        &serde_json::to_value(&input.content).map_err(AppError::internal)?,
    )?;
    if crate::lexicon::voice_versions::unsupported_dubbing(
        &headers,
        &serde_json::to_value(&current.content).map_err(AppError::internal)?,
    ) {
        return Err(invalid(crate::lexicon::voice_versions::UPGRADE_MESSAGE));
    }
    if !crate::lexicon::voice_versions::models_supported(&headers)
        && crate::lexicon::voice_versions::contains_models(
            &serde_json::to_value(&current.content).map_err(AppError::internal)?,
        )
    {
        return Err(invalid(crate::lexicon::voice_versions::UPGRADE_MESSAGE));
    }
    let mut incoming = serde_json::to_value(&input.content).map_err(AppError::internal)?;
    if crate::lexicon::voice_versions::preserve_legacy_dubbing(
        &serde_json::to_value(&current.content).map_err(AppError::internal)?,
        &mut incoming,
    )? {
        input.content = serde_json::from_value(incoming).map_err(AppError::internal)?;
    }
    crate::admin::permissions::content::require_changes(
        &authorization,
        "sentences",
        current.created_by_admin_id,
        &serde_json::to_value(&current.content).map_err(AppError::internal)?,
        &serde_json::to_value(&input.content).map_err(AppError::internal)?,
    )?;
    audio::normalize(&mut tx, admin.id, id, &mut input.content.sentence.en_text).await?;
    if !crate::lexicon::voice_versions::extended_supported(&headers)
        && crate::lexicon::voice_versions::contains_extended(
            &serde_json::to_value(&current.content).map_err(AppError::internal)?,
        )
    {
        return Err(invalid(crate::lexicon::voice_versions::UPGRADE_MESSAGE));
    }
    if !crate::lexicon::voice_versions::supported(&headers)
        && (crate::lexicon::voice_versions::contains_versions(
            &serde_json::to_value(&current.content).map_err(AppError::internal)?,
        ) || crate::lexicon::voice_versions::contains_versions(
            &serde_json::to_value(&input.content).map_err(AppError::internal)?,
        ))
    {
        return Err(invalid(crate::lexicon::voice_versions::UPGRADE_MESSAGE));
    }
    if !crate::lexicon::voice_versions::generated_supported(&headers)
        && [
            &serde_json::to_value(&current.content).map_err(AppError::internal)?,
            &serde_json::to_value(&input.content).map_err(AppError::internal)?,
        ]
        .iter()
        .any(|value| crate::lexicon::voice_versions::contains_audio(value))
    {
        return Err(invalid(crate::lexicon::voice_versions::UPGRADE_MESSAGE));
    }
    if !sentence_formatting::supported(&headers) {
        let current = read_on(&mut tx, id).await?;
        if sentence_formatting::contains_new_formats(
            &serde_json::to_value(current.content).map_err(AppError::internal)?,
        ) || sentence_formatting::contains_new_formats(
            &serde_json::to_value(&input.content).map_err(AppError::internal)?,
        ) {
            return Err(invalid(sentence_formatting::UPGRADE_MESSAGE));
        }
    }
    sqlx::query("DELETE FROM lexicon.shared_sentence_annotations WHERE sentence_id=$1")
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(AppError::internal)?;
    annotations(&mut tx, id, &input.content).await?;
    sqlx::query("UPDATE lexicon.shared_sentences SET content=$2 WHERE id=$1")
        .bind(id)
        .bind(serde_json::to_value(&input.content.sentence).map_err(AppError::internal)?)
        .execute(&mut *tx)
        .await
        .map_err(AppError::internal)?;
    bump(&mut tx, id).await?;
    audio::replace_draft(&mut tx, id, &input.content.sentence.en_text).await?;
    tx.commit().await.map_err(AppError::internal)?;
    formatting_response(&headers, StatusCode::OK, read(&state.pool, id).await?)
}

#[utoipa::path(delete,path="/api/v1/admin/lexicon/sentences/{id}",tag="admin-lexicon",security(("bearer_auth"=[])),params(("id"=Uuid,Path)),request_body=SentenceRevision,responses((status=204,description="删除或移除收录成功"),(status=400,description="输入无效"),(status=401,description="未登录"),(status=403,description="管理员不可用或无权编辑目标词条"),(status=404,description="例句或词条不存在"),(status=409,description="版本冲突"),(status=422,description="请求结构无效")))]
pub async fn delete(
    State(state): State<AppState>,
    auth: AdminAuth,
    ApiPath(id): ApiPath<Uuid>,
    ApiJson(input): ApiJson<SentenceRevision>,
) -> Result<StatusCode, AppError> {
    let admin = require_active_admin(&state, &auth).await?;
    let mut tx = state.pool.begin().await.map_err(AppError::internal)?;
    let authorization = crate::admin::permissions::lock(&mut tx, admin.id).await?;
    if !authorization.is_super_admin {
        return Err(AppError::forbidden(
            ErrorCode::Forbidden,
            "仅超管可以永久删除例句",
        ));
    }
    lock_targets(&mut tx, None, None, Some(id)).await?;
    sqlx::query("UPDATE lexicon.shared_sentences SET deleted_at=NULL,in_trash=false WHERE id=$1 AND in_trash AND revision=$2")
        .bind(id).bind(input.base_revision).execute(&mut *tx).await.map_err(AppError::internal)?;
    lock(&mut tx, id, input.base_revision).await?;
    writable_sentence(&mut tx, id, &authorization, true).await?;
    sqlx::query("DELETE FROM lexicon.shared_sentence_audio_asset_references WHERE sentence_id=$1 AND scope='draft'")
        .bind(id).execute(&mut *tx).await.map_err(AppError::internal)?;
    sqlx::query(
        "DELETE FROM speech.dubbing_dependencies WHERE owner_kind='sentence' AND owner_id=$1",
    )
    .bind(id)
    .execute(&mut *tx)
    .await
    .map_err(AppError::internal)?;
    sqlx::query("UPDATE lexicon.shared_sentences SET deleted_at=now(),updated_at=now(),revision=revision+1 WHERE id=$1").bind(id).execute(&mut *tx).await.map_err(AppError::internal)?;
    sqlx::query("DELETE FROM lexicon.shared_sentence_annotations WHERE sentence_id=$1")
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(AppError::internal)?;
    sqlx::query("DELETE FROM lexicon.shared_sentence_collections WHERE sentence_id=$1")
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(AppError::internal)?;
    tx.commit().await.map_err(AppError::internal)?;
    Ok(StatusCode::NO_CONTENT)
}

fn selected_literal(text: &str, segments: &[SentenceSourceRangeV1]) -> Result<String, AppError> {
    let tokens = tokenize(text);
    let first = segments
        .first()
        .ok_or_else(|| invalid("请选择完整单词或短语"))?;
    let last = segments.last().unwrap();
    for segment in segments {
        if !tokens.iter().any(|t| t.range.start == segment.start)
            || !tokens.iter().any(|t| t.range.end == segment.end)
        {
            return Err(invalid("请选择完整单词，不能截取单词的一部分"));
        }
    }
    if tokens
        .iter()
        .any(|t| t.range.start > first.start && t.range.start < last.end && t.hard_boundary_before)
    {
        return Err(invalid("关联短语不能跨越句子边界"));
    }
    normalize_headword(
        &segments
            .iter()
            .map(|s| s.surface.as_str())
            .collect::<Vec<_>>()
            .join(" "),
    )
    .map(|value| value.key)
    .map_err(|_| invalid("所选文字不能构成单词或短语"))
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SentenceTargetSurface {
    pub surface: String,
    pub dialect: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SentenceEntryTarget {
    pub id: Uuid,
    pub headword: String,
    pub kind: String,
    pub surfaces: Vec<SentenceTargetSurface>,
}
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SentenceEntryTargets {
    pub items: Vec<SentenceEntryTarget>,
    pub total: i64,
}
#[derive(Debug, Deserialize, IntoParams)]
pub struct SentenceTargetQuery {
    pub entry_id: Option<Uuid>,
    pub context_entry_id: Option<Uuid>,
    pub q: Option<String>,
    pub kind: Option<String>,
    pub dialect: Option<String>,
    pub page: Option<i64>,
}

// Both candidate discovery and write validation use the same effective forms.
// Initial keys only belong to an unfilled skeleton; they cannot revive a changed lemma.
const TARGET_FORMS: &str = r#"
WITH effective AS NOT MATERIALIZED (
    SELECT e.id, e.kind, COALESCE(p.label, '') AS headword,
           CASE WHEN e.id=$1 OR e.current_publication_id IS NULL THEN 'draft' ELSE 'current_publication' END AS scope,
           e.current_publication_id
    FROM lexicon.entries e
    LEFT JOIN lexicon.entry_presentation_projection p ON p.entry_id=e.id
    WHERE e.archived_at IS NULL AND e.language='en' AND e.kind IN ('word','phrase')
      AND ($3::uuid IS NULL OR e.id=$3)
      AND ($5::text IS NULL OR e.kind=$5)
), forms AS (
    SELECT e.id,e.kind,e.headword,s.surface,s.normalized_surface,s.dialect_scope AS dialect
    FROM effective e JOIN lexicon.surface_sources s ON s.entry_id=e.id
    WHERE NOT s.is_deleted AND s.language='en' AND s.normalization_version=$2
      AND s.content_scope=e.scope
      AND (e.scope='draft' OR s.publication_id=e.current_publication_id)
      AND ($4::text IS NULL OR s.normalized_surface=$4)
      AND ($6::text IS NULL OR $6='common' OR s.dialect_scope=$6)
    UNION
    SELECT e.id,e.kind,e.headword,substring(k FROM 4),substring(k FROM 4),left(k,2)
    FROM effective e JOIN lexicon.v3_entry_state st ON st.entry_id=e.id
    JOIN lexicon.entry_editor_projection p ON p.entry_id=e.id
    CROSS JOIN LATERAL unnest(st.initial_headword_keys) k
    WHERE e.scope='draft' AND COALESCE(jsonb_array_length(p.forms->'pos'),0)=0
      AND NOT EXISTS(SELECT 1 FROM lexicon.surface_sources s WHERE s.entry_id=e.id AND NOT s.is_deleted AND s.content_scope='draft')
      AND ($4::text IS NULL OR substring(k FROM 4)=$4)
      AND ($6::text IS NULL OR $6='common' OR left(k,2)=$6)
), matched AS (
    SELECT DISTINCT id,kind,headword FROM forms
), page AS (
    SELECT * FROM matched ORDER BY headword,id LIMIT 50 OFFSET $7
)
SELECT (SELECT count(*) FROM matched)::bigint AS total,
    COALESCE(jsonb_agg(jsonb_build_object('id',p.id,'kind',p.kind,'headword',p.headword,
      'surfaces',(SELECT jsonb_agg(jsonb_build_object('surface',f.surface,'dialect',f.dialect) ORDER BY f.dialect,f.surface) FROM forms f WHERE f.id=p.id)) ORDER BY p.headword,p.id),'[]'::jsonb) AS items
FROM page p
"#;

async fn target_forms(
    conn: &mut PgConnection,
    context: Option<Uuid>,
    entry: Option<Uuid>,
    query: Option<&SentenceTargetQuery>,
) -> Result<SentenceEntryTargets, AppError> {
    let normalized = query
        .and_then(|q| q.q.as_ref())
        .map(|s| normalize_headword(s).map(|v| v.key))
        .transpose()
        .map_err(|_| invalid("所选词面无效"))?;
    let row = sqlx::query(TARGET_FORMS)
        .bind(context)
        .bind(HEADWORD_NORMALIZATION_VERSION)
        .bind(entry)
        .bind(normalized)
        .bind(query.and_then(|q| q.kind.as_deref()))
        .bind(query.and_then(|q| q.dialect.as_deref()))
        .bind((query.and_then(|q| q.page).unwrap_or(1) - 1) * 50)
        .fetch_one(conn)
        .await
        .map_err(AppError::internal)?;
    Ok(SentenceEntryTargets {
        total: row.get("total"),
        items: serde_json::from_value(row.get("items")).map_err(AppError::internal)?,
    })
}

async fn validate_targets(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    content: &SharedSentenceContent,
    context: Option<Uuid>,
    context_sense: Option<Uuid>,
) -> Result<(), AppError> {
    if context.is_some_and(|entry| !content.annotations.iter().any(|a| matches!(a.target,SentenceTarget::Linked{target_entry_id,target_sense_id,..} if target_entry_id==entry && Some(target_sense_id)==context_sense))) {
        return Err(invalid("请先将句中的单词或短语关联到当前词义"));
    }
    for annotation in &content.annotations {
        match &annotation.target {
            SentenceTarget::EntryOnly { .. } => {
                return Err(invalid("旧关联尚未选择具体词义，请补全或清除"));
            }
            SentenceTarget::Pending { .. } => {}
            SentenceTarget::Linked { .. } => {
                let link = annotation
                    .target
                    .as_text_link(annotation.id, annotation.source_segments.clone())
                    .unwrap();
                let valid = crate::lexicon::service::text_links::validate_shared_sentence_target(
                    tx,
                    &link,
                    &annotation.source_dialect,
                )
                .await
                .map_err(crate::lexicon::handler::map_error)?;
                if !valid {
                    return Err(invalid(
                        "关联词义或词形已失效，请按词条、词形、词义重新选择",
                    ));
                }
            }
        }
    }
    Ok(())
}

#[utoipa::path(get,path="/api/v1/admin/lexicon/sentences/targets",tag="admin-lexicon",security(("bearer_auth"=[])),params(SentenceTargetQuery),responses((status=200,body=SentenceEntryTargets),(status=400,description="查询参数无效"),(status=401,description="未登录"),(status=403,description="无权编辑词条"),(status=404,description="词条不存在"),(status=409,description="词条已归档")))]
pub async fn targets(
    State(state): State<AppState>,
    auth: AdminAuth,
    ApiQuery(q): ApiQuery<SentenceTargetQuery>,
) -> Result<Json<SentenceEntryTargets>, AppError> {
    let authorization = crate::admin::permissions::load(&state, &auth).await?;
    authorization.require("sentences.access")?;
    let page = q.page.unwrap_or(1);
    if !(1..=100000).contains(&page)
        || (q.entry_id.is_none() && q.q.is_none())
        || q.kind
            .as_ref()
            .is_some_and(|k| !["word", "phrase"].contains(&k.as_str()))
        || q.dialect
            .as_ref()
            .is_some_and(|d| !["common", "uk", "us"].contains(&d.as_str()))
    {
        return Err(invalid("词条查询参数无效"));
    }
    let mut tx = state.pool.begin().await.map_err(AppError::internal)?;
    if let Some(id) = q.context_entry_id {
        writable_entry(&mut tx, id, &authorization).await?;
    }
    Ok(Json(
        target_forms(&mut tx, q.context_entry_id, q.entry_id, Some(&q)).await?,
    ))
}
