//! Current relational rows derived from the saved draft. Node identities outlive these rows.
use super::{forms, model::NextDraft};
use crate::error::{AppError, ErrorCode};
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::{PgConnection, types::Json};
use uuid::Uuid;

#[derive(Serialize)]
struct Node {
    id: Uuid,
    kind: &'static str,
    parent_id: Option<Uuid>,
}

async fn claim(conn: &mut PgConnection, entry: Uuid, nodes: &[Node]) -> Result<(), AppError> {
    if nodes.is_empty() {
        return Ok(());
    }
    let nodes = Json(nodes);
    sqlx::query(
        "INSERT INTO lexicon_next.nodes(id, entry_id, kind, parent_id)
         SELECT id, $1, kind, parent_id
         FROM jsonb_to_recordset($2) AS desired(id uuid, kind text, parent_id uuid)
         ORDER BY id ON CONFLICT (id) DO NOTHING",
    )
    .bind(entry)
    .bind(nodes)
    .execute(&mut *conn)
    .await
    .map_err(AppError::internal)?;

    // A concurrent claimant may have committed while the INSERT waited. Recheck in a new statement.
    let mismatch: bool = sqlx::query_scalar(
        "SELECT EXISTS (
             SELECT 1 FROM jsonb_to_recordset($2) AS desired(id uuid, kind text, parent_id uuid)
             LEFT JOIN lexicon_next.nodes saved ON saved.id = desired.id
             WHERE saved.entry_id IS DISTINCT FROM $1 OR saved.kind IS DISTINCT FROM desired.kind
                OR saved.parent_id IS DISTINCT FROM desired.parent_id
         )",
    )
    .bind(entry)
    .bind(nodes)
    .fetch_one(conn)
    .await
    .map_err(AppError::internal)?;
    if mismatch {
        return Err(AppError::conflict(
            ErrorCode::StableNodeIdChanged,
            None,
            "node identity belongs to another entry, kind or meaning",
        ));
    }
    Ok(())
}

async fn insert_rows(
    conn: &mut PgConnection,
    sql: &'static str,
    rows: &[Value],
) -> Result<(), AppError> {
    if !rows.is_empty() {
        sqlx::query(sql)
            .bind(Json(rows))
            .execute(conn)
            .await
            .map_err(AppError::internal)?;
    }
    Ok(())
}

pub(super) async fn insert(
    conn: &mut PgConnection,
    entry: Uuid,
    draft: &NextDraft,
) -> Result<(), AppError> {
    let mut roots = Vec::new();
    let mut children = Vec::new();
    let mut form_rows = Vec::new();
    let mut sense_rows = Vec::new();
    let mut definition_rows = Vec::new();
    let mut equivalent_rows = Vec::new();

    for group in draft.sense_groups.iter().flatten() {
        roots.push(Node {
            id: group.id,
            kind: "sense_group",
            parent_id: None,
        });
    }
    for (order, form) in forms::projection(draft)?.into_iter().enumerate() {
        roots.push(Node {
            id: form.id,
            kind: "form",
            parent_id: None,
        });
        form_rows.push(
            json!({"id": form.id, "locale": form.locale, "text": form.text, "sort_order": order}),
        );
    }
    for (order, sense) in draft.senses.iter().enumerate() {
        roots.push(Node {
            id: sense.id,
            kind: "sense",
            parent_id: None,
        });
        sense_rows.push(
            json!({"id": sense.id, "part_of_speech": sense.part_of_speech, "sort_order": order}),
        );
        let child = |id, kind| Node {
            id,
            kind,
            parent_id: Some(sense.id),
        };
        for relation in sense.relations.iter().flatten() {
            children.push(child(relation.id, "relation"));
        }
        for (order, definition) in sense.definitions.iter().enumerate() {
            children.push(child(definition.id, "definition"));
            definition_rows.push(json!({
                "id": definition.id, "sense_id": sense.id, "locale": definition.locale,
                "text": definition.text, "style": definition.style, "sort_order": order
            }));
        }
        for (order, equivalent) in sense.equivalents.iter().enumerate() {
            children.push(child(equivalent.id, "equivalent"));
            equivalent_rows.push(json!({
                "id": equivalent.id, "sense_id": sense.id, "locale": equivalent.locale,
                "text": equivalent.text, "sort_order": order, "metadata": equivalent.metadata
            }));
        }
    }

    // Verify all parent identities before any child INSERT can hit the composite parent foreign key.
    claim(conn, entry, &roots).await?;
    claim(conn, entry, &children).await?;
    insert_rows(conn,
        "INSERT INTO lexicon_next.forms (id,locale,text,sort_order)
         SELECT id,locale,text,sort_order FROM jsonb_to_recordset($1) AS r(id uuid,locale text,text text,sort_order integer)",
        &form_rows).await?;
    insert_rows(conn,
        "INSERT INTO lexicon_next.senses (id,part_of_speech,sort_order)
         SELECT id,part_of_speech,sort_order FROM jsonb_to_recordset($1) AS r(id uuid,part_of_speech text,sort_order integer)",
        &sense_rows).await?;
    insert_rows(conn,
        "INSERT INTO lexicon_next.definitions (id,sense_id,locale,text,style,sort_order)
         SELECT id,sense_id,locale,text,style,sort_order FROM jsonb_to_recordset($1) AS r(id uuid,sense_id uuid,locale text,text text,style text,sort_order integer)",
        &definition_rows).await?;
    insert_rows(conn,
        "INSERT INTO lexicon_next.equivalents (id,sense_id,locale,text,sort_order,metadata)
         SELECT id,sense_id,locale,text,sort_order,metadata FROM jsonb_to_recordset($1) AS r(id uuid,sense_id uuid,locale text,text text,sort_order integer,metadata jsonb)",
        &equivalent_rows).await?;
    Ok(())
}
