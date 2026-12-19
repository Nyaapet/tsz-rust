use super::{dto::*, question::AnswerSnapshot, repository::*, translation};
use crate::{
    api::ApiPath,
    auth::extract::AuthUser,
    error::{AppError, ErrorCode},
    lexicon_next::publication_model::NextPublicationSnapshot,
    state::AppState,
};
use axum::{
    Json,
    extract::State,
    http::{HeaderMap, header},
};
use uuid::Uuid;

#[utoipa::path(get, path="/api/v1/me/learning-runs/{id}/questions/{question_id}/choice-explanation",
    tag="learning_tasks", operation_id="read_choice_explanation", security(("bearer_auth"=[])),
    params(("id"=Uuid,Path),("question_id"=Uuid,Path),
        ("x-tsz-learning-capabilities"=String, Header, description="沿用本轮题目列表请求的全部能力，包含 choice-v1，英选中另需 choice-en-to-zh-v1")),
    responses((status=200,body=LearningChoiceExplanation),(status=400),(status=401),
        (status=403,description="请先完成作答"),(status=404,description="单选题不存在或来源不可用"),
        (status=409,description="学习设置或轮次冲突")))]
pub async fn read(
    State(state): State<AppState>,
    auth: AuthUser,
    ApiPath((id, question_id)): ApiPath<(Uuid, Uuid)>,
) -> Result<(HeaderMap, Json<LearningChoiceExplanation>), AppError> {
    let task_id = run_task(&state.pool, &auth, id).await?;
    let lists = task_lists(&state.pool, &auth, task_id).await?;
    let mut tx = begin(&state.pool, &auth, &lists).await?;
    task(&mut tx, &auth, task_id).await?;
    let run = run(&mut tx, &auth, id).await?;
    let missing = || AppError::not_found("题目不存在");
    let q = questions(&mut tx, id)
        .await?
        .into_iter()
        .find(|q| q.id == question_id)
        .ok_or_else(missing)?;
    let access =
        sources_for_questions(&mut tx, &auth, &lists, &run, std::slice::from_ref(&q)).await?;
    if !access.available(&q) {
        return Err(missing());
    }
    let snapshot: AnswerSnapshot =
        serde_json::from_value(q.answer_snapshot).map_err(AppError::internal)?;
    let choice = snapshot
        .choice
        .filter(|c| !c.deferred && c.options.len() == 4)
        .ok_or_else(missing)?;
    if run.practice_mode.as_deref() == Some(super::skills::MODE)
        && run.state != LearningRunState::Completed
    {
        return Err(AppError::forbidden(
            ErrorCode::Forbidden,
            "请先完成本批主练",
        ));
    }
    if q.feedback_pending || !answers(&mut tx, id).await?.contains_key(&question_id) {
        return Err(AppError::forbidden(ErrorCode::Forbidden, "请先完成作答"));
    }
    let options = choice
        .options
        .iter()
        .map(|option| {
            Ok(LearningChoicePair {
                option_id: option.option_id.clone(),
                spelling: option.spelling.clone(),
                definition: choice.definition_for(option)?.to_owned(),
            })
        })
        .collect::<Result<Vec<_>, AppError>>()?;
    let target = &choice.content.target;
    let example = if let Some(usage) = choice.usage.filter(|u| u.is_sentence == Some(true)) {
        choice
            .usage_translation
            .map(|translation| LearningChoiceExample {
                text: usage.text,
                translation,
                highlight_start: usage.highlight_start,
                highlight_end: usage.highlight_end,
            })
    } else {
        let published = sqlx::query_scalar::<_, serde_json::Value>(
            "SELECT snapshot FROM lexicon_next.publications WHERE id=$1 AND entry_id=$2
         AND jsonb_array_length(snapshot->'sentence_resources') > 0",
        )
        .bind(target.source.publication_id)
        .bind(target.source.entry_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(AppError::internal)?;
        let context = serde_json::from_value(run.settings_snapshot).map_err(AppError::internal)?;
        published
            .map(decode_publication)
            .transpose()?
            .and_then(|doc| translation::choice_example(&doc, target, &context))
    };
    learner(&mut tx, &auth).await?;
    tx.commit().await.map_err(AppError::internal)?;
    let mut headers = HeaderMap::new();
    headers.insert(header::CACHE_CONTROL, "private, no-store".parse().unwrap());
    Ok((
        headers,
        Json(LearningChoiceExplanation {
            question_id,
            options,
            example,
        }),
    ))
}

pub(super) fn decode_publication(
    mut raw: serde_json::Value,
) -> Result<NextPublicationSnapshot, AppError> {
    if let Some(draft) = raw.get_mut("draft") {
        crate::lexicon_next::model::strip_legacy_creation_detection(draft);
    }
    serde_json::from_value(raw).map_err(AppError::internal)
}

#[test]
fn choice_explanation_accepts_legacy_creation_metadata() {
    let snapshot = serde_json::json!({
        "draft":{"schema_version":1,"forms":[],"headword":"bat","senses":[],"creation_detection":{}},
        "sentence_resources":[],"relation_targets":[]
    });
    assert_eq!(decode_publication(snapshot).unwrap().draft.headword, "bat");
}
