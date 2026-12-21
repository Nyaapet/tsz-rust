//! Management of language drafts without projecting them into the V1 content schema.
use super::{language, list_model::*};
use crate::{
    admin::{AdminAuth, permissions},
    error::{AppError, ErrorCode},
    lexicon::{
        dto::{EntryNameVariantV3, SharedFormsStepContentV3},
        v3_projection::workspace_name_variants_from_saved_forms,
    },
};
use sqlx::{PgPool, Postgres, QueryBuilder};
use uuid::Uuid;

// Numeric annotations distinguish entries with the same original headword.
// Inflected or regional forms can still appear in match results, but they do
// not create an annotation conflict by themselves.
const SAME_NAME: &str = r#"e.status<>'archived' AND other.status<>'archived' AND other.target_language=e.target_language AND other.medium_locale=e.medium_locale AND other.kind=e.kind AND other.id<>e.id AND NOT EXISTS(SELECT FROM private_practice.copies managed WHERE managed.entry_id=other.id)
 AND lexicon_next.headword_key(other.headword) COLLATE "und-x-icu"
    = lexicon_next.headword_key(e.headword) COLLATE "und-x-icu""#;

pub(super) fn select(medium_locale: Option<&str>) -> QueryBuilder<Postgres> {
    select_with_name_source(medium_locale, false)
}

fn select_with_name_source(
    medium_locale: Option<&str>,
    include_name_variants: bool,
) -> QueryBuilder<Postgres> {
    let name_source = if include_name_variants {
        "NULLIF(current.document->'form_editor', 'null'::jsonb) AS name_source,
        (SELECT initial.document->>'headword' FROM lexicon_next.draft_revisions initial
          WHERE initial.entry_id=e.id AND initial.revision=1) AS creation_headword,"
    } else {
        ""
    };
    let mut sql = QueryBuilder::new(format!(
        r#"SELECT e.id,e.target_language,e.kind,e.headword,e.owner_id,e.revision,e.lifecycle_revision,e.status,
    e.created_at,e.updated_at,creator.display_name AS created_by_name,editor.display_name AS updated_by_name,
    e.annotation,e.annotation_revision,
    {name_source}
    EXISTS(SELECT 1 FROM lexicon_next.entries other WHERE {SAME_NAME}) AS annotation_visible,
    ARRAY(SELECT DISTINCT s.part_of_speech FROM lexicon_next.senses s JOIN lexicon_next.nodes n ON n.id=s.id
      WHERE n.entry_id=e.id AND s.part_of_speech IS NOT NULL
      UNION SELECT p->>'pos' FROM jsonb_array_elements(COALESCE(current.document->'form_editor'->'pos','[]'::jsonb)) p ORDER BY 1) AS part_of_speech,
    ARRAY(SELECT l FROM unnest(public.cefr_levels_through('C2')) WITH ORDINALITY AS level(l,ord)
      WHERE EXISTS(SELECT FROM jsonb_array_elements(current.document->'senses') s WHERE s->>'level'=l) ORDER BY ord) AS levels,
    COALESCE((SELECT d.text FROM lexicon_next.definitions d JOIN lexicon_next.nodes n ON n.id=d.id WHERE n.entry_id=e.id
      AND ("#
    ));
    sql.push_bind(medium_locale).push("::text IS NULL OR d.locale=").push_bind(medium_locale).push(r#")
      ORDER BY CASE d.locale WHEN 'zh-Hans' THEN 0 WHEN 'zh-Hant' THEN 1 ELSE 2 END,d.sort_order,d.id LIMIT 1),
    (SELECT q.text FROM lexicon_next.equivalents q JOIN lexicon_next.nodes n ON n.id=q.id WHERE n.entry_id=e.id
      AND ("#).push_bind(medium_locale).push("::text IS NULL OR q.locale=").push_bind(medium_locale).push(r#")
      ORDER BY CASE q.locale WHEN 'zh-Hans' THEN 0 WHEN 'zh-Hant' THEN 1 ELSE 2 END,q.sort_order,q.id LIMIT 1)) AS gloss,
    COALESCE((SELECT jsonb_agg(jsonb_build_object('id',f.id,'locale',f.locale,'text',f.text) ORDER BY f.sort_order,f.id)
      FROM lexicon_next.forms f JOIN lexicon_next.nodes n ON n.id=f.id WHERE n.entry_id=e.id),'[]'::jsonb) AS forms
    FROM lexicon_next.entries e JOIN admins creator ON creator.id=e.owner_id
    JOIN lexicon_next.draft_revisions current ON current.entry_id=e.id AND current.revision=e.revision
    JOIN admins editor ON editor.id=current.actor_id"#);
    sql
}
fn headword_keyword(query: &NextWorkspaceQuery) -> Option<&str> {
    query
        .headword
        .as_deref()
        .map(str::trim)
        .filter(|word| !word.is_empty())
}

pub(super) fn filter(sql: &mut QueryBuilder<Postgres>, query: &NextWorkspaceQuery) {
    sql.push(" WHERE NOT EXISTS(SELECT FROM private_practice.copies managed WHERE managed.entry_id=e.id) AND ");
    if let Some(status) = &query.status {
        sql.push("e.status=").push_bind(status);
    } else {
        sql.push("e.status<>'archived'");
    }
    if let Some(language) = &query.target_language {
        sql.push(" AND e.target_language=").push_bind(language);
    }
    if let Some(locale) = &query.medium_locale {
        sql.push(" AND e.medium_locale=").push_bind(locale);
    }
    if let Some(word) = headword_keyword(query) {
        sql.push(" AND (position(lower(").push_bind(word).push(") in lower(e.headword))>0 OR EXISTS(SELECT 1 FROM lexicon_next.forms f JOIN lexicon_next.nodes n ON n.id=f.id WHERE n.entry_id=e.id AND position(lower(").push_bind(word).push(") in lower(f.text))>0))");
    }
    if let Some(gloss) = query
        .gloss
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        sql.push(" AND (EXISTS(SELECT 1 FROM lexicon_next.definitions d JOIN lexicon_next.nodes n ON n.id=d.id WHERE n.entry_id=e.id");
        if let Some(locale) = &query.medium_locale {
            sql.push(" AND d.locale=").push_bind(locale);
        }
        sql.push(" AND position(lower(").push_bind(gloss).push(") in lower(d.text))>0) OR EXISTS(SELECT 1 FROM lexicon_next.equivalents q JOIN lexicon_next.nodes n ON n.id=q.id WHERE n.entry_id=e.id");
        if let Some(locale) = &query.medium_locale {
            sql.push(" AND q.locale=").push_bind(locale);
        }
        sql.push(" AND position(lower(")
            .push_bind(gloss)
            .push(") in lower(q.text))>0))");
    }
    if let Some(kind) = &query.kind {
        sql.push(" AND e.kind=").push_bind(kind);
    }
    if let Some(pos) = &query.pos {
        sql.push(" AND (EXISTS(SELECT 1 FROM lexicon_next.senses s JOIN lexicon_next.nodes n ON n.id=s.id WHERE n.entry_id=e.id AND s.part_of_speech=").push_bind(pos).push(") OR EXISTS(SELECT 1 FROM lexicon_next.draft_revisions r, jsonb_array_elements(COALESCE(r.document->'form_editor'->'pos','[]'::jsonb)) p WHERE r.entry_id=e.id AND r.revision=e.revision AND p->>'pos'=").push_bind(pos).push("))");
    }
    if let Some(level) = &query.level {
        sql.push(" AND EXISTS(SELECT 1 FROM lexicon_next.draft_revisions r, jsonb_array_elements(r.document->'senses') s WHERE r.entry_id=e.id AND r.revision=e.revision AND s->>'level'=")
            .push_bind(level).push(")");
    }
    if let Some(owner) = query.created_by {
        sql.push(" AND e.owner_id=").push_bind(owner);
    }
    if let Some(updater) = query.updated_by {
        sql.push(" AND EXISTS(SELECT 1 FROM lexicon_next.draft_revisions updated_revision WHERE updated_revision.entry_id=e.id AND updated_revision.revision=e.revision AND updated_revision.actor_id=")
            .push_bind(updater)
            .push(")");
    }
    if let Some(from) = query.created_from {
        sql.push(" AND e.created_at>=").push_bind(from);
    }
    if let Some(to) = query.created_to {
        sql.push(" AND e.created_at<").push_bind(to);
    }
}
pub(super) fn validate(query: &NextWorkspaceQuery) -> Result<(), AppError> {
    if let Some(target) = &query.target_language {
        // Query historical languages too, without enabling new-language draft creation.
        if !(2..=3).contains(&target.len()) || !target.bytes().all(|c| c.is_ascii_lowercase()) {
            return Err(language::invalid());
        }
    }
    if query
        .medium_locale
        .as_deref()
        .is_some_and(|locale| !["zh-Hans", "zh-Hant"].contains(&locale))
    {
        return Err(language::unavailable());
    }
    let page = query.page.unwrap_or(1);
    let size = query.page_size.unwrap_or(20);
    if page == 0
        || !(1..=100).contains(&size)
        || query
            .headword
            .as_ref()
            .is_some_and(|v| v.chars().count() > 200)
        || query
            .gloss
            .as_ref()
            .is_some_and(|v| v.chars().count() > 5000)
        || query
            .kind
            .as_deref()
            .is_some_and(|v| !["word", "phrase"].contains(&v))
        || query
            .status
            .as_deref()
            .is_some_and(|v| !["draft", "published", "archived"].contains(&v))
        || query
            .pos
            .as_deref()
            .is_some_and(|v| !language::valid_pos(v))
        || query
            .level
            .as_deref()
            .is_some_and(|v| !crate::cefr::LEVELS.contains(&v))
        || query
            .created_from
            .zip(query.created_to)
            .is_some_and(|(a, b)| a >= b)
    {
        return Err(language::invalid());
    }
    Ok(())
}
#[derive(sqlx::FromRow)]
struct WorkspaceNameRow {
    #[sqlx(flatten)]
    entry: NextWorkspaceEntry,
    name_source: Option<sqlx::types::Json<SharedFormsStepContentV3>>,
    creation_headword: Option<String>,
}

impl WorkspaceNameRow {
    fn into_entry(self) -> Result<NextWorkspaceEntry, AppError> {
        let mut entry = self.entry;
        let mut variants = match self.name_source {
            Some(sqlx::types::Json(editor)) => {
                let forms = editor.resolve().map_err(|error| {
                    AppError::internal(anyhow::anyhow!("invalid workspace form editor: {error}"))
                })?;
                workspace_name_variants_from_saved_forms(&forms)
            }
            None => Vec::new(),
        };
        if variants.is_empty()
            && let Some(text) = self.creation_headword
        {
            variants.push(EntryNameVariantV3 {
                text,
                dialects: Vec::new(),
            });
        }
        entry.name_variants = Some(variants);
        Ok(entry)
    }
}

pub async fn list(
    pool: &PgPool,
    query: NextWorkspaceQuery,
    include_name_variants: bool,
) -> Result<NextWorkspaceList, AppError> {
    validate(&query)?;
    let page = query.page.unwrap_or(1);
    let size = query.page_size.unwrap_or(20);
    let mut tx = pool.begin().await.map_err(AppError::internal)?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .execute(&mut *tx)
        .await
        .map_err(AppError::internal)?;
    let mut count = QueryBuilder::new("SELECT count(*) FROM lexicon_next.entries e");
    filter(&mut count, &query);
    let total = count
        .build_query_scalar()
        .fetch_one(&mut *tx)
        .await
        .map_err(AppError::internal)?;
    let mut rows = select_with_name_source(query.medium_locale.as_deref(), include_name_variants);
    // Page readable entries before projecting names, homonyms, forms and glosses.
    rows.push(" JOIN (SELECT e.id");
    let (page_rank_order, result_rank_order) = if let Some(word) = headword_keyword(&query) {
        rows.push(
            r#", (SELECT CASE
                    WHEN lower(e.headword) = search.term THEN 0
                    ELSE LEAST(
                        CASE WHEN starts_with(lower(e.headword), search.term) THEN 2 ELSE 3 END,
                        COALESCE((
                            SELECT min(CASE
                                WHEN lower(f.text) = search.term THEN 1
                                WHEN starts_with(lower(f.text), search.term) THEN 2
                            END)
                            FROM lexicon_next.forms f JOIN lexicon_next.nodes n ON n.id=f.id
                            WHERE n.entry_id=e.id
                        ), 3)
                    )
                END FROM (SELECT lower("#,
        )
        .push_bind(word)
        .push(") AS term) search) AS match_rank");
        ("match_rank, ", "page.match_rank, ")
    } else {
        ("", "")
    };
    rows.push(
        " FROM lexicon_next.entries e
                JOIN lexicon_next.draft_revisions page_revision
                  ON page_revision.entry_id=e.id AND page_revision.revision=e.revision",
    );
    filter(&mut rows, &query);
    rows.push(" ORDER BY ")
        .push(page_rank_order)
        .push("e.created_at DESC,e.id DESC LIMIT ")
        .push_bind(i64::from(size))
        .push(" OFFSET ")
        .push_bind(i64::from(page - 1) * i64::from(size))
        .push(") page ON page.id=e.id ORDER BY ")
        .push(result_rank_order)
        .push("e.created_at DESC,e.id DESC");
    let items = if include_name_variants {
        rows.build_query_as::<WorkspaceNameRow>()
            .fetch_all(&mut *tx)
            .await
            .map_err(AppError::internal)?
            .into_iter()
            .map(WorkspaceNameRow::into_entry)
            .collect::<Result<Vec<_>, _>>()?
    } else {
        rows.build_query_as()
            .fetch_all(&mut *tx)
            .await
            .map_err(AppError::internal)?
    };
    tx.commit().await.map_err(AppError::internal)?;
    Ok(NextWorkspaceList {
        items,
        pagination: crate::api::page_meta(page, size, total),
    })
}
pub async fn get(pool: &PgPool, id: Uuid) -> Result<NextWorkspaceEntry, AppError> {
    select(None)
        .push(" WHERE e.id=")
        .push_bind(id)
        .build_query_as()
        .fetch_optional(pool)
        .await
        .map_err(AppError::internal)?
        .ok_or_else(|| AppError::not_found("lexicon-next entry not found"))
}
pub async fn stats(
    pool: &PgPool,
    query: NextWorkspaceQuery,
) -> Result<NextWorkspaceStats, AppError> {
    validate(&query)?;
    let mut sql = QueryBuilder::new(
        r#"SELECT count(*) AS total,
        count(*) FILTER(WHERE (e.created_at AT TIME ZONE 'Asia/Shanghai')::date=(now() AT TIME ZONE 'Asia/Shanghai')::date) AS today,
        count(*) FILTER(WHERE date_trunc('month',e.created_at AT TIME ZONE 'Asia/Shanghai')=date_trunc('month',now() AT TIME ZONE 'Asia/Shanghai')) AS month
        FROM lexicon_next.entries e"#,
    );
    filter(&mut sql, &query);
    sql.build_query_as()
        .fetch_one(pool)
        .await
        .map_err(AppError::internal)
}
pub async fn creators(
    pool: &PgPool,
    query: NextWorkspaceQuery,
) -> Result<Vec<NextWorkspaceCreator>, AppError> {
    validate(&query)?;
    let mut sql = QueryBuilder::new(
        "SELECT DISTINCT a.id,a.display_name FROM admins a JOIN lexicon_next.entries e ON e.owner_id=a.id",
    );
    filter(&mut sql, &query);
    sql.push(" ORDER BY a.display_name,a.id")
        .build_query_as()
        .fetch_all(pool)
        .await
        .map_err(AppError::internal)
}

pub async fn updaters(
    pool: &PgPool,
    query: NextWorkspaceQuery,
) -> Result<Vec<NextWorkspaceCreator>, AppError> {
    validate(&query)?;
    let mut sql = QueryBuilder::new(
        "SELECT DISTINCT a.id,a.display_name FROM admins a JOIN lexicon_next.draft_revisions current ON current.actor_id=a.id JOIN lexicon_next.entries e ON e.id=current.entry_id AND e.revision=current.revision",
    );
    filter(&mut sql, &query);
    sql.push(" ORDER BY a.display_name,a.id")
        .build_query_as()
        .fetch_all(pool)
        .await
        .map_err(AppError::internal)
}
fn annotation_conflict() -> AppError {
    AppError::conflict(
        ErrorCode::AnnotationConflict,
        Some("annotation"),
        "同名词条的标注必须填写，且不能重复",
    )
}

pub(super) fn annotation_write_error(error: sqlx::Error) -> AppError {
    if error.as_database_error().and_then(|db| db.constraint())
        == Some("active_entry_annotation_unique")
    {
        return annotation_conflict();
    }
    AppError::internal(error)
}

pub async fn annotation(
    pool: &PgPool,
    auth: &AdminAuth,
    id: Uuid,
    input: NextAnnotationInput,
) -> Result<NextAnnotationResult, AppError> {
    let annotation = input
        .annotation
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty());
    if input.base_annotation_revision < 1
        || annotation.is_some_and(|v| v.len() > 20 || !v.bytes().all(|b| b.is_ascii_digit()))
    {
        return Err(language::invalid());
    }
    let mut tx = pool.begin().await.map_err(AppError::internal)?;
    permissions::lock_session(&mut tx, auth, "words.edit").await?;
    // Same lock as create/save: membership and annotations cannot change while checked.
    super::repository::lock_list_writers(&mut tx).await?;
    let (owner, version, status): (Uuid,i64,String) = sqlx::query_as("SELECT owner_id,annotation_revision,status FROM lexicon_next.entries WHERE id=$1 FOR UPDATE")
        .bind(id).fetch_optional(&mut *tx).await.map_err(AppError::internal)?.ok_or_else(|| AppError::not_found("entry not found"))?;
    permissions::lock(&mut tx, auth.subject)
        .await?
        .require_owned_action("words.edit", owner)?;
    if status == "archived" {
        return Err(AppError::conflict(
            ErrorCode::EntryArchived,
            None,
            "归档词条不能修改标注",
        ));
    }
    if version != input.base_annotation_revision {
        return Err(AppError::conflict(
            ErrorCode::RevisionConflict,
            Some("base_annotation_revision"),
            "标注已变化，请重新打开后确认",
        ));
    }
    if annotation.is_none() {
        let has_homonym: bool = QueryBuilder::<Postgres>::new(
            "SELECT EXISTS(SELECT FROM lexicon_next.entries e JOIN lexicon_next.entries other ON ",
        )
        .push(SAME_NAME)
        .push(" WHERE e.id=")
        .push_bind(id)
        .push(")")
        .build_query_scalar()
        .fetch_one(&mut *tx)
        .await
        .map_err(AppError::internal)?;
        if has_homonym {
            return Err(annotation_conflict());
        }
    }
    let annotation_revision = sqlx::query_scalar("UPDATE lexicon_next.entries SET annotation=$2,annotation_revision=annotation_revision+CASE WHEN annotation IS DISTINCT FROM $2 THEN 1 ELSE 0 END WHERE id=$1 RETURNING annotation_revision")
        .bind(id).bind(annotation).fetch_one(&mut *tx).await.map_err(annotation_write_error)?;
    tx.commit().await.map_err(AppError::internal)?;
    Ok(NextAnnotationResult {
        entry_id: id,
        annotation: annotation.map(str::to_owned),
        annotation_revision,
    })
}
pub async fn command(
    pool: &PgPool,
    auth: &AdminAuth,
    mut input: NextListCommand,
) -> Result<NextListCommandResult, AppError> {
    if input.items.is_empty()
        || input.items.len() > 50
        || input.request_id.is_nil()
        || input
            .items
            .iter()
            .any(|v| v.base_revision < 1 || v.base_lifecycle_revision < 1)
    {
        return Err(language::invalid());
    }
    input.items.sort_by_key(|v| v.entry_id);
    if input
        .items
        .windows(2)
        .any(|v| v[0].entry_id == v[1].entry_id)
    {
        return Err(language::invalid());
    }
    let permission = match input.action {
        NextListAction::Archive => "words.archive",
        NextListAction::Restore => "words.restore",
        NextListAction::Delete => "words.access",
    };
    let request = serde_json::to_value(&input).map_err(AppError::internal)?;
    let mut tx = pool.begin().await.map_err(AppError::internal)?;
    permissions::lock_session(&mut tx, auth, permission).await?;
    let authorization = permissions::lock(&mut tx, auth.subject).await?;
    if matches!(input.action, NextListAction::Delete) {
        authorization.require_super_admin()?;
    }
    super::repository::lock_list_writers(&mut tx).await?;
    let existing: Option<(serde_json::Value, serde_json::Value)> = sqlx::query_as(
        "SELECT request,result FROM lexicon_next.list_commands WHERE actor_id=$1 AND request_id=$2",
    )
    .bind(auth.subject)
    .bind(input.request_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(AppError::internal)?;
    if let Some((old, result)) = existing {
        if old != request {
            return Err(AppError::conflict(
                ErrorCode::RevisionConflict,
                None,
                "请求标识已用于其他操作",
            ));
        }
        // Delete is super-only; all other ownership checks still apply on replay.
        if !matches!(input.action, NextListAction::Delete) {
            for target in &input.items {
                let owner: Uuid =
                    sqlx::query_scalar("SELECT owner_id FROM lexicon_next.entries WHERE id=$1")
                        .bind(target.entry_id)
                        .fetch_optional(&mut *tx)
                        .await
                        .map_err(AppError::internal)?
                        .ok_or_else(|| AppError::not_found("entry not found"))?;
                authorization.require_owned_action(permission, owner)?;
            }
        }
        return serde_json::from_value(result).map_err(AppError::internal);
    }
    for target in &input.items {
        let (owner,revision,lifecycle,status): (Uuid,i64,i64,String) = sqlx::query_as("SELECT owner_id,revision,lifecycle_revision,status FROM lexicon_next.entries WHERE id=$1 FOR UPDATE")
            .bind(target.entry_id).fetch_optional(&mut *tx).await.map_err(AppError::internal)?.ok_or_else(|| AppError::not_found("entry not found"))?;
        if !matches!(input.action, NextListAction::Delete) {
            authorization.require_owned_action(permission, owner)?;
        }
        if revision != target.base_revision || lifecycle != target.base_lifecycle_revision {
            return Err(AppError::conflict(
                ErrorCode::RevisionConflict,
                None,
                "词条已变化，请刷新列表并重新选择",
            ));
        }
        let required = if matches!(input.action, NextListAction::Archive) {
            "draft"
        } else {
            "archived"
        };
        if status != required
            && !(matches!(input.action, NextListAction::Archive) && status == "published")
        {
            return Err(AppError::conflict(
                ErrorCode::RevisionConflict,
                None,
                "词条状态已变化，请刷新列表",
            ));
        }
        if matches!(
            input.action,
            NextListAction::Restore | NextListAction::Delete
        ) {
            super::test_purge::ensure_lifecycle_available(&mut tx, target.entry_id).await?;
            if matches!(input.action, NextListAction::Delete)
                && crate::test_resources::entry_run(&mut tx, target.entry_id)
                    .await?
                    .is_some()
            {
                return Err(AppError::conflict(
                    ErrorCode::RevisionConflict,
                    None,
                    "已登记的测试词条必须通过专用清理回收",
                ));
            }
        }
        if matches!(
            input.action,
            NextListAction::Archive | NextListAction::Delete
        ) {
            super::relations::ensure_not_referenced(&mut tx, target.entry_id, &[]).await?;
        }
        if matches!(input.action, NextListAction::Delete)
            && super::dialect_pairs::project(&mut tx, target.entry_id, revision, false)
                .await?
                .iter()
                .any(|s| s.paired)
        {
            return Err(AppError::conflict(
                ErrorCode::RevisionConflict,
                None,
                "词义仍有方言配对，请先恢复并解除配对",
            ));
        }
        let has_publication: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM lexicon_next.publications WHERE entry_id=$1)",
        )
        .bind(target.entry_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(AppError::internal)?;
        if has_publication {
            if matches!(input.action, NextListAction::Delete) {
                return Err(AppError::conflict(
                    ErrorCode::RevisionConflict,
                    None,
                    "有发布历史的词条不能永久删除",
                ));
            }
            authorization.require_owned_action("words.publish", owner)?;
        }
        match input.action {
            NextListAction::Archive | NextListAction::Restore => {
                let next = if matches!(input.action, NextListAction::Archive) {
                    "archived"
                } else if has_publication {
                    "published"
                } else {
                    "draft"
                };
                sqlx::query("UPDATE lexicon_next.entries SET status=$2,lifecycle_revision=lifecycle_revision+1 WHERE id=$1")
                    .bind(target.entry_id).bind(next).execute(&mut *tx).await.map_err(annotation_write_error)?;
                if next == "published" {
                    super::learning_publication::project_current(&mut tx, target.entry_id).await?;
                } else if next == "archived" {
                    crate::learning_tasks::plans::refresh_check_in_replacements(
                        &mut tx,
                        target.entry_id,
                    )
                    .await?;
                }
            }
            NextListAction::Delete => {
                // Only new-language drafts exist here; FK checks remain enabled.
                for sql in [
                    "DELETE FROM lexicon_next.equivalents WHERE id IN (SELECT id FROM lexicon_next.nodes WHERE entry_id=$1)",
                    "DELETE FROM lexicon_next.definitions WHERE id IN (SELECT id FROM lexicon_next.nodes WHERE entry_id=$1)",
                    "DELETE FROM lexicon_next.senses WHERE id IN (SELECT id FROM lexicon_next.nodes WHERE entry_id=$1)",
                    "DELETE FROM lexicon_next.forms WHERE id IN (SELECT id FROM lexicon_next.nodes WHERE entry_id=$1)",
                ] {
                    sqlx::query(sql)
                        .bind(target.entry_id)
                        .execute(&mut *tx)
                        .await
                        .map_err(AppError::internal)?;
                }
                sqlx::query("DELETE FROM lexicon_next.nodes WHERE entry_id=$1")
                    .bind(target.entry_id)
                    .execute(&mut *tx)
                    .await
                    .map_err(AppError::internal)?;
                sqlx::query("DELETE FROM lexicon_next.draft_revisions WHERE entry_id=$1")
                    .bind(target.entry_id)
                    .execute(&mut *tx)
                    .await
                    .map_err(AppError::internal)?;
                sqlx::query("DELETE FROM lexicon_next.entries WHERE id=$1")
                    .bind(target.entry_id)
                    .execute(&mut *tx)
                    .await
                    .map_err(AppError::internal)?;
                // Historical revisions of a surviving endpoint still name the pair.
                sqlx::query("DELETE FROM lexicon_next.dialect_pairs p WHERE $1 IN (p.gb_entry,p.us_entry) AND NOT EXISTS (SELECT FROM lexicon_next.entries e WHERE e.id IN(p.gb_entry,p.us_entry))")
                    .bind(target.entry_id).execute(&mut *tx).await.map_err(AppError::internal)?;
            }
        }
    }
    let entry_ids: Vec<_> = input.items.iter().map(|item| item.entry_id).collect();
    if matches!(input.action, NextListAction::Archive) {
        // Check only publications that remain effective after the whole batch.
        // Draft references (including archived drafts) were checked separately above.
        let referenced: bool = sqlx::query_scalar(
            "SELECT EXISTS(
                SELECT 1 FROM lexicon_next.entries e
                JOIN LATERAL (
                    SELECT snapshot FROM lexicon_next.publications
                    WHERE entry_id=e.id ORDER BY lifecycle_revision DESC LIMIT 1
                ) p ON true
                CROSS JOIN LATERAL jsonb_array_elements(p.snapshot->'relation_targets') r
                WHERE e.status='published'
                  AND r->>'entry_id' IN (SELECT id::text FROM unnest($1::uuid[]) AS ids(id))
            )",
        )
        .bind(&entry_ids)
        .fetch_one(&mut *tx)
        .await
        .map_err(AppError::internal)?;
        if referenced {
            return Err(AppError::conflict(
                ErrorCode::RevisionConflict,
                None,
                "词条仍被已发布拓展词引用，请先更新引用方",
            ));
        }
    }
    if matches!(
        input.action,
        NextListAction::Archive | NextListAction::Delete
    ) {
        super::definition_associations::ensure_not_referenced(
            &mut tx,
            &entry_ids,
            matches!(input.action, NextListAction::Delete),
        )
        .await?;
        super::components::ensure_target_not_referenced(
            &mut tx,
            crate::lexicon::dto::AssociationTargetSource::LexiconNext,
            &entry_ids,
            &entry_ids,
            matches!(input.action, NextListAction::Delete),
        )
        .await?;
    }
    if matches!(input.action, NextListAction::Restore) {
        // Check the final batch state so restoring a source and its target is order independent.
        super::components::ensure_restorable(&mut tx, &entry_ids).await?;
        super::definition_associations::ensure_restorable(&mut tx, &entry_ids).await?;
        let unavailable: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM lexicon_next.entries e JOIN LATERAL (SELECT snapshot FROM lexicon_next.publications WHERE entry_id=e.id ORDER BY lifecycle_revision DESC LIMIT 1) p ON true CROSS JOIN LATERAL jsonb_array_elements(p.snapshot->'relation_targets') r WHERE e.id=ANY($1) AND e.status='published' AND NOT EXISTS(SELECT 1 FROM lexicon_next.entries target WHERE target.id=(r->>'entry_id')::uuid AND target.status='published'))")
            .bind(&entry_ids).fetch_one(&mut *tx).await.map_err(AppError::internal)?;
        if unavailable {
            return Err(AppError::conflict(
                ErrorCode::RevisionConflict,
                None,
                "已发布拓展词的目标尚未恢复，请先恢复目标或一并恢复",
            ));
        }
    }
    let result = NextListCommandResult { entry_ids };
    sqlx::query("INSERT INTO lexicon_next.list_commands(actor_id,request_id,request,result) VALUES($1,$2,$3,$4)")
        .bind(auth.subject).bind(input.request_id).bind(request).bind(serde_json::to_value(&result).map_err(AppError::internal)?)
        .execute(&mut *tx).await.map_err(AppError::internal)?;
    tx.commit().await.map_err(AppError::internal)?;
    Ok(result)
}
