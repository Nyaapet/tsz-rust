//! Resolve only frozen references, and only while the source and the original
//! archive generation are still available. Never expose answer or note data.
use super::common::*;
use crate::{
    error::AppError,
    wordlists::{
        dto::{CustomWord, WordlistItem, WordlistItems, WordlistItemsQuery, WordlistQuery},
        service,
    },
};
use uuid::Uuid;
#[derive(sqlx::FromRow)]
struct Row {
    item_id: Uuid,
    position: i32,
    custom_word: Option<sqlx::types::Json<CustomWord>>,
    entry_id: Option<Uuid>,
    publication_id: Option<Uuid>,
    snapshot: Option<serde_json::Value>,
    is_next: Option<bool>,
}
pub(super) async fn items(
    tx: &mut Tx<'_>,
    id: Uuid,
    list: Uuid,
    query: WordlistItemsQuery,
) -> Result<WordlistItems> {
    let (page, size, q) = service::pagination(&WordlistQuery {
        page: query.page,
        page_size: query.page_size,
        q: query.q,
    })?;
    let offset = i64::from(page - 1) * i64::from(size);
    let order = service::item_order(query.sort);
    let (revision,frozen):(i64,Option<serde_json::Value>)=sqlx::query_as("SELECT t.revision,s.reading_items FROM class_sources s JOIN class_tasks t ON t.id=s.task_id
 JOIN class_source_access a ON a.task_id=s.task_id AND a.wordlist_id=s.wordlist_id
 WHERE t.kind='fixed' AND s.task_id=$1 AND s.wordlist_id=$2 AND a.available")
 .bind(id).bind(list).fetch_optional(&mut **tx).await.map_err(AppError::internal)?.ok_or_else(missing)?;
    let frozen = frozen.ok_or_else(changed)?;
    const FILTER:&str=" FROM jsonb_to_recordset($1) i(item_id uuid, position int, custom_word jsonb, entry_id uuid, publication_id uuid, generation bigint)
 LEFT JOIN learning_source.current_publications live ON live.entry_id=i.entry_id AND live.wordlist_archive_generation=i.generation AND live.teaching_eligible
 LEFT JOIN learning_source.publications p ON p.id=i.publication_id AND p.entry_id=live.entry_id AND p.content_schema_version=3
 WHERE $2='' OR strpos(lower(COALESCE(i.custom_word->>'word',p.snapshot#>>'{presentation,label}')),lower($2))>0";
    let total = sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT count(*) {FILTER}")))
        .bind(&frozen)
        .bind(&q)
        .fetch_one(&mut **tx)
        .await
        .map_err(AppError::internal)?;
    let mut rows:Vec<Row>=sqlx::query_as(sqlx::AssertSqlSafe(format!("SELECT i.item_id,i.position,i.custom_word,i.entry_id,p.id publication_id,p.snapshot,p.is_next {FILTER} ORDER BY {order} LIMIT $3 OFFSET $4")))
 .bind(&frozen).bind(&q).bind(i64::from(size)).bind(offset).fetch_all(&mut **tx).await.map_err(AppError::internal)?;
    let labels = service::reading_labels(tx).await?;
    let mut entries = service::project_publications(
        rows.iter_mut()
            .filter_map(|r| {
                Some((
                    r.entry_id?,
                    r.publication_id?,
                    r.snapshot.take()?,
                    r.is_next?,
                ))
            })
            .collect(),
        Some(&labels),
    )?;
    let items = rows
        .into_iter()
        .map(|r| WordlistItem {
            item_id: Some(r.item_id),
            entry_id: r.entry_id,
            position: r.position,
            custom_word: r.custom_word.map(|w| w.0),
            author_note: None,
            entry: r.entry_id.and_then(|id| entries.remove(&id)),
        })
        .collect();
    Ok(WordlistItems {
        items,
        revision,
        pagination: crate::api::page_meta(page, size, total),
    })
}
