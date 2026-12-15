//! Per-resource revisions are stamps from the global clock. A stale editor
//! cannot overwrite a deleted and subsequently re-created thread (ABA).
use super::{MAX_DOCUMENT_BYTES, NextStudioDocument, document, present};
use crate::{
    admin::AdminAuth,
    api::{ApiJson, ApiPath, ApiQuery},
    error::{AppError, ErrorCode},
    state::AppState,
};
use axum::{Json, extract::State};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{PgConnection, Postgres, Transaction};
use std::collections::HashSet;
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(deny_unknown_fields)]
pub(crate) struct ThreadQuery {
    #[param(minimum = 1, maximum = 2147483647)]
    page: i32,
    #[param(minimum = 1, maximum = 100)]
    page_size: i32,
    q: Option<String>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct NextStudioThreadSummary {
    id: String,
    title: String,
    pinned: bool,
    archived: bool,
    #[schema(minimum = 0)]
    turn_count: i32,
    #[schema(minimum = 1)]
    revision: i64,
    #[schema(minimum = 0)]
    match_index: Option<i32>,
    match_text: Option<String>,
}

#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct NextStudioThreadPage {
    #[schema(minimum = 1, maximum = 2147483647)]
    page: i32,
    #[schema(minimum = 1, maximum = 100)]
    page_size: i32,
    #[schema(minimum = 0)]
    total: i64,
    #[schema(minimum = 0)]
    revision: i64,
    items: Vec<NextStudioThreadSummary>,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct NextStudioDeletion {
    #[schema(min_length = 1)]
    id: String,
    #[schema(minimum = 1)]
    revision: i64,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct NextStudioChanges {
    /// Thread JSON, revision zero creates a new thread.
    upserts: Vec<NextStudioDocument>,
    deletes: Vec<NextStudioDeletion>,
    /// JSON object containing only format, templates and library.
    #[serde(default, deserialize_with = "present")]
    #[schema(nullable = false)]
    catalog: Option<NextStudioDocument>,
}

#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct NextStudioThreadRevision {
    id: String,
    #[schema(minimum = 1)]
    revision: i64,
}

#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct NextStudioChangeResult {
    #[schema(minimum = 1)]
    revision: i64,
    threads: Vec<NextStudioThreadRevision>,
    #[schema(minimum = 0)]
    catalog_revision: i64,
}

pub(super) fn conflict() -> AppError {
    AppError::conflict(
        ErrorCode::RevisionConflict,
        Some("revision"),
        "工作台已在其他页面保存，请保留本地内容并核对最新版本",
    )
}

fn invalid() -> AppError {
    AppError::unprocessable(
        ErrorCode::InvalidRequestBody,
        "无法识别会话或目录，请先导出工作台并核对内容和版本",
    )
}

fn limit() -> AppError {
    AppError::request_error(
        ErrorCode::PayloadTooLarge,
        "工作台内容超过 32 MiB，请精简后再保存",
    )
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Catalog {
    format: u8,
    templates: Vec<Value>,
    library: Vec<Value>,
}

impl Catalog {
    fn parse(value: Value) -> Result<Self, AppError> {
        let data: Self = serde_json::from_value(value).map_err(|_| invalid())?;
        let mut ids = HashSet::new();
        if !matches!(data.format, 1 | 2)
            || data.templates.iter().any(|item| {
                !document::template(item, data.format) || !ids.insert(item["id"].as_str())
            })
            || !data.library.iter().all(document::reference)
        {
            return Err(invalid());
        }
        Ok(data)
    }
}

fn parse(document: &str) -> Result<Value, AppError> {
    if document.len() > MAX_DOCUMENT_BYTES {
        return Err(limit());
    }
    serde_json::from_str(document).map_err(|_| invalid())
}

struct Thread {
    id: String,
    title: String,
    pinned: bool,
    archived: bool,
    turn_count: i32,
    terms: Vec<String>,
    indices: Vec<Option<i32>>,
}

impl Thread {
    fn parse(row: &Value, format: u8) -> Result<Self, AppError> {
        if !document::thread(row, format) {
            return Err(invalid());
        }
        let id = row["id"]
            .as_str()
            .filter(|id| !id.is_empty() && !id.contains('\0'))
            .ok_or_else(invalid)?;
        let title = row["title"].as_str().ok_or_else(invalid)?;
        let turns = row["turns"].as_array().ok_or_else(invalid)?;
        let flag = |key: &str| {
            row.get(key)
                .map_or(Ok(false), |v| v.as_bool().ok_or_else(invalid))
        };
        let mut thread = Self {
            id: id.into(),
            title: title.into(),
            pinned: flag("pinned")?,
            archived: flag("archived")?,
            turn_count: turns.len() as i32,
            terms: vec![],
            indices: vec![],
        };
        let mut add = |v: &Value, index| -> Result<(), AppError> {
            let text = v.as_str().ok_or_else(invalid)?;
            if text.contains('\0') {
                return Err(invalid());
            }
            if !text.is_empty() {
                thread.terms.push(text.to_owned());
                thread.indices.push(index);
            }
            Ok(())
        };
        add(&row["title"], None)?;
        add(&row["rules"], None)?;
        add(&row["name"], None)?;
        if !row["section"].is_string() {
            return Err(invalid());
        }
        for reference in row["references"].as_array().ok_or_else(invalid)? {
            add(&reference["name"], None)?;
            add(&reference["text"], None)?;
        }
        for (i, turn) in turns.iter().enumerate() {
            let index = Some(i as i32);
            add(&turn["question"], index)?;
            add(&turn["answer"], index)?;
            for key in ["instruction", "rules"] {
                if let Some(field) = turn.get(key) {
                    add(field, index)?;
                }
            }
            for source in turn["sources"].as_array().ok_or_else(invalid)? {
                add(source, index)?;
            }
            if let Some(images) = turn.get("images") {
                for image in images.as_array().ok_or_else(invalid)? {
                    add(&image["name"], index)?;
                }
            }
        }
        Ok(thread)
    }

    async fn insert(
        &self,
        db: &mut PgConnection,
        actor: Uuid,
        revision: i64,
        ordinal: usize,
        document: &str,
    ) -> Result<(), AppError> {
        let result = sqlx::query(
            "INSERT INTO lexicon_next.studio_threads(actor_id,id,revision,ordinal,title,pinned,archived,turn_count,document,terms,turn_indices)
            VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11) ON CONFLICT DO NOTHING"
        )
        .bind(actor)
        .bind(&self.id).bind(revision).bind(ordinal as i32).bind(&self.title).bind(self.pinned)
         .bind(self.archived).bind(self.turn_count).bind(document).bind(&self.terms).bind(&self.indices)
         .execute(db).await.map_err(AppError::internal)?;
        if result.rows_affected() == 0 {
            return Err(conflict());
        }
        Ok(())
    }
}

#[derive(Default, sqlx::FromRow)]
struct Versions {
    revision: i64,
    catalog_revision: i64,
    original: Option<String>,
    legacy: bool,
}

// Lock the same actor row as legacy PUT. The first partial access projects a
// supported v1/v2 document once, retaining the verbatim backup until a write.
// Unrecognised documents remain usable through the legacy endpoint only.
async fn open(
    state: &AppState,
    actor: Uuid,
    write: bool,
) -> Result<(Transaction<'static, Postgres>, Versions), AppError> {
    let mut tx = state.pool.begin().await.map_err(AppError::internal)?;
    if write {
        let created = sqlx::query(
            r#"INSERT INTO lexicon_next.studio_documents(actor_id,revision,catalog)
        VALUES($1,1,'{"format":2,"templates":[],"library":[]}') ON CONFLICT DO NOTHING"#,
        )
        .bind(actor)
        .execute(&mut *tx)
        .await
        .map_err(AppError::internal)?;
        if created.rows_affected() == 1 {
            return Ok((tx, Versions::default()));
        }
    }
    let mut versions = sqlx::query_as::<_, Versions>(
        "SELECT revision,catalog_revision,CASE WHEN catalog IS NULL THEN document END AS original,
          CASE WHEN document IS NOT NULL AND catalog IS NOT NULL THEN (catalog::json->>'format')='1' ELSE false END AS legacy
         FROM lexicon_next.studio_documents WHERE actor_id=$1 FOR UPDATE",
    )
    .bind(actor)
    .fetch_optional(&mut *tx)
    .await
    .map_err(AppError::internal)?
    .unwrap_or_default();
    if let Some(original) = versions.original.take() {
        let mut value = parse(&original)?;
        let rows = value
            .as_object_mut()
            .and_then(|obj| obj.remove("threads"))
            .ok_or_else(invalid)?;
        let catalog = Catalog::parse(value)?;
        let mut seen = HashSet::new();
        for (ordinal, row) in rows.as_array().ok_or_else(invalid)?.iter().enumerate() {
            let thread = Thread::parse(row, catalog.format)?;
            if !seen.insert(thread.id.clone()) {
                return Err(invalid());
            }
            thread
                .insert(&mut tx, actor, versions.revision, ordinal, &row.to_string())
                .await?;
        }
        versions.legacy = catalog.format == 1;
        versions.catalog_revision = versions.revision;
        sqlx::query("UPDATE lexicon_next.studio_documents SET catalog=$2,catalog_revision=revision WHERE actor_id=$1")
            .bind(actor).bind(serde_json::to_string(&catalog).map_err(AppError::internal)?)
            .execute(&mut *tx).await.map_err(AppError::internal)?;
    }
    Ok((tx, versions))
}

#[utoipa::path(get,path="/api/v1/admin/lexicon-next/studio/catalog",tag="admin-lexicon-next",security(("bearer_auth"=[])),
 responses((status=200,body=NextStudioDocument),(status=401),(status=403),(status=422)))]
pub(crate) async fn catalog(
    State(state): State<AppState>,
    auth: AdminAuth,
) -> Result<Json<NextStudioDocument>, AppError> {
    let (mut tx, versions) = open(&state, auth.subject, false).await?;
    let doc = if versions.catalog_revision == 0 {
        NextStudioDocument::default()
    } else {
        sqlx::query_as("SELECT catalog AS document,catalog_revision AS revision FROM lexicon_next.studio_documents WHERE actor_id=$1")
            .bind(auth.subject).fetch_one(&mut *tx).await.map_err(AppError::internal)?
    };
    tx.commit().await.map_err(AppError::internal)?;
    Ok(Json(doc))
}

#[utoipa::path(get,path="/api/v1/admin/lexicon-next/studio/threads/{id}",tag="admin-lexicon-next",security(("bearer_auth"=[])),
 params(("id"=String,Path,min_length=1)),responses((status=200,body=NextStudioDocument),(status=401),(status=403),(status=404),(status=422)))]
pub(crate) async fn thread(
    State(state): State<AppState>,
    auth: AdminAuth,
    ApiPath(id): ApiPath<String>,
) -> Result<Json<NextStudioDocument>, AppError> {
    let (mut tx, _) = open(&state, auth.subject, false).await?;
    // Browsers resolve dot segments before routing. Only the URL path uses
    // escaping. Documents, summaries and delete commands keep the original ID.
    let id = match id.strip_prefix('~') {
        Some(rest) if matches!(rest, "." | "..") || rest.starts_with('~') => rest,
        _ => id.as_str(),
    };
    if id.contains('\0') {
        return Err(invalid());
    }
    let doc = sqlx::query_as(
        "SELECT document,revision FROM lexicon_next.studio_threads WHERE actor_id=$1 AND id=$2",
    )
    .bind(auth.subject)
    .bind(id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(AppError::internal)?;
    tx.commit().await.map_err(AppError::internal)?;
    doc.map(Json)
        .ok_or_else(|| AppError::not_found("未找到该工作台会话"))
}

#[utoipa::path(get,path="/api/v1/admin/lexicon-next/studio/threads",tag="admin-lexicon-next",security(("bearer_auth"=[])),
 params(ThreadQuery),responses((status=200,body=NextStudioThreadPage),(status=400),(status=401),(status=403),(status=422)))]
pub(crate) async fn threads(
    State(state): State<AppState>,
    auth: AdminAuth,
    ApiQuery(query): ApiQuery<ThreadQuery>,
) -> Result<Json<NextStudioThreadPage>, AppError> {
    let ThreadQuery { page, page_size, q } = query;
    let q = q.as_deref().unwrap_or_default().trim();
    if page < 1 || !(1..=100).contains(&page_size) || q.contains('\0') {
        return Err(AppError::bad_request(
            ErrorCode::InvalidQuery,
            "请核对搜索条件和分页参数",
        ));
    }
    let (mut tx, versions) = open(&state, auth.subject, false).await?;
    let (total, items) = if versions.revision == 0 {
        (0, Vec::new())
    } else {
        type PageRows = sqlx::types::Json<Vec<NextStudioThreadSummary>>;
        let (total, sqlx::types::Json(items)) = sqlx::query_as::<_,(i64,PageRows)>(
        "WITH matches AS MATERIALIZED (
           SELECT t.id,title,pinned,archived,turn_count,revision,ordinal,m.match_index,m.match_text
           FROM lexicon_next.studio_threads t
           LEFT JOIN LATERAL (
               SELECT turn_no AS match_index,substr(term,greatest(1,strpos(lower(term),lower($2))-32),120) AS match_text
               FROM unnest(t.terms,t.turn_indices) AS f(term,turn_no)
               WHERE $2 <> '' AND strpos(lower(term),lower($2))>0 LIMIT 1
           ) m ON true
           WHERE actor_id=$1 AND ($2='' OR m.match_text IS NOT NULL)
         )
         SELECT count(*),COALESCE((SELECT json_agg(p) FROM (
           SELECT id,title,pinned,archived,turn_count,revision,match_index,match_text FROM matches
           ORDER BY pinned DESC,revision DESC,ordinal LIMIT $3 OFFSET $4
         ) p),'[]'::json) FROM matches"
        ).bind(auth.subject).bind(q).bind(page_size).bind(i64::from(page-1)*i64::from(page_size))
        .fetch_one(&mut *tx).await.map_err(AppError::internal)?;
        (total, items)
    };
    tx.commit().await.map_err(AppError::internal)?;
    Ok(Json(NextStudioThreadPage {
        page,
        page_size,
        total,
        revision: versions.revision,
        items,
    }))
}

async fn remove(
    db: &mut PgConnection,
    actor: Uuid,
    id: &str,
    expected: i64,
) -> Result<(), AppError> {
    let result = sqlx::query(
        "DELETE FROM lexicon_next.studio_threads WHERE actor_id=$1 AND id=$2 AND revision=$3",
    )
    .bind(actor)
    .bind(id)
    .bind(expected)
    .execute(db)
    .await
    .map_err(AppError::internal)?;
    if result.rows_affected() == 0 {
        return Err(conflict());
    }
    Ok(())
}

#[utoipa::path(post,path="/api/v1/admin/lexicon-next/studio/changes",tag="admin-lexicon-next",security(("bearer_auth"=[])),
 request_body=NextStudioChanges,responses((status=200,body=NextStudioChangeResult),(status=401),(status=403),(status=409),(status=413),(status=422)))]
pub(crate) async fn changes(
    State(state): State<AppState>,
    auth: AdminAuth,
    ApiJson(input): ApiJson<NextStudioChanges>,
) -> Result<Json<NextStudioChangeResult>, AppError> {
    let actor = auth.subject;
    let mut seen = HashSet::new();
    let mut rows = Vec::with_capacity(input.upserts.len());
    for upsert in input.upserts {
        let thread = Thread::parse(&parse(&upsert.document)?, 2)?;
        if upsert.revision < 0 || !seen.insert(thread.id.clone()) {
            return Err(invalid());
        }
        rows.push((upsert, thread));
    }
    for deletion in &input.deletes {
        if deletion.revision < 1
            || deletion.id.is_empty()
            || deletion.id.contains('\0')
            || !seen.insert(deletion.id.clone())
        {
            return Err(invalid());
        }
    }
    if seen.is_empty() && input.catalog.is_none() {
        return Err(invalid());
    }
    let (mut tx, versions) = open(&state, actor, true).await?;
    // A restored v1 snapshot may be newer than a v2 tab creating a new
    // thread. Require the catalog stamp as proof the tab saw the rollback.
    if versions.legacy && input.catalog.is_none() {
        return Err(conflict());
    }
    let revision = versions.revision + 1;
    let mut catalog_revision = versions.catalog_revision;
    let catalog = if let Some(doc) = input.catalog {
        if doc.revision < 0 {
            return Err(invalid());
        }
        if doc.revision != catalog_revision {
            return Err(conflict());
        }
        let mut catalog = Catalog::parse(parse(&doc.document)?)?;
        catalog.format = 2;
        catalog_revision = revision;
        Some(serde_json::to_string(&catalog).map_err(AppError::internal)?)
    } else {
        None
    };
    for item in input.deletes {
        remove(&mut tx, actor, &item.id, item.revision).await?;
    }
    let mut threads = Vec::with_capacity(rows.len());
    for (ordinal, (doc, thread)) in rows.into_iter().enumerate() {
        if doc.revision > 0 {
            remove(&mut tx, actor, &thread.id, doc.revision).await?;
        }
        thread
            .insert(&mut tx, actor, revision, ordinal, &doc.document)
            .await?;
        threads.push(NextStudioThreadRevision {
            id: thread.id,
            revision,
        });
    }
    sqlx::query(
        "UPDATE lexicon_next.studio_documents SET revision=$2,document=NULL,
        catalog=COALESCE($3,catalog),catalog_revision=$4,updated_at=clock_timestamp()
        WHERE actor_id=$1",
    )
    .bind(actor)
    .bind(revision)
    .bind(catalog)
    .bind(catalog_revision)
    .execute(&mut *tx)
    .await
    .map_err(AppError::internal)?;
    // octet_length(text) reads TOAST lengths without assembling the export.
    let size: i64 = sqlx::query_scalar(
        r#"SELECT octet_length(catalog) + octet_length(',"threads":[]') +
        (SELECT COALESCE(sum(octet_length(document)),0)+greatest(count(*)-1,0)
         FROM lexicon_next.studio_threads WHERE actor_id=$1)
        FROM lexicon_next.studio_documents WHERE actor_id=$1"#,
    )
    .bind(actor)
    .fetch_one(&mut *tx)
    .await
    .map_err(AppError::internal)?;
    if size > MAX_DOCUMENT_BYTES as i64 {
        return Err(limit());
    }
    tx.commit().await.map_err(AppError::internal)?;
    Ok(Json(NextStudioChangeResult {
        revision,
        threads,
        catalog_revision,
    }))
}
