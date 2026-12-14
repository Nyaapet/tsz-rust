//! Whole-question review for an active private practice grant. No public recall,
//! dictionary edits, or general-purpose permissions are granted by an assignment.
use crate::learning_tasks::question::structured::curated::recommend::{
    self, ReviewScan, ReviewTarget, SuggestedQuestion,
};
use axum::{Json, extract::State, http::HeaderMap};
use serde::{Deserialize, Serialize};
use sqlx::types::Json as DbJson;
use std::collections::BTreeMap;
use utoipa::ToSchema;
mod feedback;
use feedback::{FeedbackKind, ReviewChanges};
use uuid::Uuid;

use crate::{
    admin::{AdminAuth, permissions},
    api::ApiJson,
    error::{AppError, ErrorCode},
    learning_tasks::{
        question::structured::curated::{self, ReviewCandidate, Selection, Sheet},
        repository::{self, Tx, conflict, invalid},
    },
    state::AppState,
    test_resources,
};

#[derive(Clone, Debug, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Exclusion {
    target_definition_id: Uuid,
    distractor_definition_id: Uuid,
    reason: String,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum WithdrawalScope {
    Ordinary,
    Combination,
    Structure,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ReviewCommand {
    Workspace,
    Scan,
    Recommend {
        target: ReviewTarget,
    },
    Replace {
        selection: Selection,
        material_hash: String,
        keep_definition_id: Uuid,
        excluded: Vec<Uuid>,
    },
    Feedback {
        request_id: Uuid,
        target: ReviewTarget,
        kind: FeedbackKind,
        selection: Option<Selection>,
        material_hash: Option<String>,
        definition_id: Option<Uuid>,
    },
    Catalog,
    Inspect {
        selection: Selection,
    },
    Read {
        id: Uuid,
    },
    Save {
        request_id: Uuid,
        selection: Selection,
        material_hash: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        previous_id: Option<Uuid>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        recommended: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        work_seconds: Option<u32>,
        coverage: String,
        topic: String,
        pairs: Vec<Exclusion>,
    },
    Submit {
        request_id: Uuid,
        id: Uuid,
        revision: i64,
        reviewer_id: Uuid,
    },
    Approve {
        request_id: Uuid,
        id: Uuid,
        revision: i64,
        material_hash: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        work_seconds: Option<u32>,
        confirmed_pairs: Vec<Exclusion>,
        comment: String,
    },
    Return {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        dispute_definition_id: Option<Uuid>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        work_seconds: Option<u32>,
        request_id: Uuid,
        id: Uuid,
        revision: i64,
        comment: String,
    },
    Publish {
        request_id: Uuid,
        id: Uuid,
        revision: i64,
        #[serde(default)]
        clear_block: Option<Uuid>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        clear_blocks: Vec<Uuid>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        clear_disputes: Option<bool>,
    },
    Withdraw {
        request_id: Uuid,
        id: Uuid,
        revision: i64,
        scope: WithdrawalScope,
        reason: String,
    },
}

#[derive(Clone, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
pub struct ReviewProposal {
    coverage: String,
    topic: String,
    pairs: Vec<Exclusion>,
}

#[derive(Default, Serialize, Deserialize, ToSchema)]
pub struct PrivateReviewReceipt {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    recommendations_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    scan: Option<ReviewScan>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    suggestions: Option<Vec<SuggestedQuestion>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    rejections: Option<BTreeMap<String, usize>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    recorded: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    changes: Option<ReviewChanges>,

    #[serde(skip_serializing_if = "Option::is_none")]
    owner: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reviewers: Option<Vec<PrivateReviewer>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    items: Option<Vec<ReviewSummary>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    revision: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    state: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    material_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    material: Option<Sheet>,
    #[serde(skip_serializing_if = "Option::is_none")]
    proposal: Option<ReviewProposal>,
    #[serde(skip_serializing_if = "Option::is_none")]
    review_comment: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    withdrawal_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    can_escalate_withdrawal: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    candidates: Option<Vec<ReviewCandidate>>,
}

#[derive(sqlx::FromRow)]
struct Record {
    id: Uuid,
    revision: i64,
    state: String,
    reviewer_id: Option<Uuid>,
    material_hash: String,
    material: DbJson<Sheet>,
    proposal: DbJson<ReviewProposal>,
    changes: Option<DbJson<ReviewChanges>>,
    review_comment: Option<String>,
    withdrawal_reason: Option<String>,
    comparison_id: Option<Uuid>,
    can_escalate_withdrawal: bool,
}

impl Record {
    fn receipt(self) -> PrivateReviewReceipt {
        PrivateReviewReceipt {
            id: Some(self.id),
            revision: Some(self.revision),
            state: Some(self.state),
            material: Some(self.material.0),
            material_hash: Some(self.material_hash),
            proposal: Some(self.proposal.0),
            changes: self.changes.map(|v| v.0),
            review_comment: self.review_comment,
            withdrawal_reason: self.withdrawal_reason,
            can_escalate_withdrawal: self.can_escalate_withdrawal.then_some(true),
            ..Default::default()
        }
    }
}

fn denied() -> AppError {
    AppError::forbidden(
        ErrorCode::Forbidden,
        "仅限批次所有者和当前送审版本的指定复核人",
    )
}

fn validate_note(text: &str) -> Result<(), AppError> {
    if text.trim().is_empty() || text.chars().count() > 1000 {
        return Err(invalid("请填写具体审核依据，最多 1000 字"));
    }
    Ok(())
}

fn validate_pairs(sheet: &Sheet, pairs: &[Exclusion]) -> Result<(), AppError> {
    if pairs.len() != 4 {
        return Err(invalid("请逐一核对四组释义"));
    }
    let mut reasons = std::collections::HashSet::new();
    for left in &sheet.correct {
        for right in &sheet.distractors {
            let pair = pairs
                .iter()
                .find(|p| {
                    p.target_definition_id == left.source.definition_id
                        && p.distractor_definition_id == right.source.definition_id
                })
                .ok_or_else(|| invalid("排斥依据必须覆盖每个正项与每个干扰项"))?;
            validate_note(&pair.reason)?;
            if !reasons.insert(pair.reason.trim()) {
                return Err(invalid("请针对每组释义分别填写排斥依据"));
            }
        }
    }
    Ok(())
}

struct Scope {
    batch: String,
    list: Uuid,
    student: Uuid,
    owner: Uuid,
    actor: Uuid,
}

#[derive(Serialize, Deserialize, ToSchema, sqlx::FromRow)]
pub struct PrivateReviewer {
    id: Uuid,
    display_name: String,
}

#[derive(Serialize, Deserialize, ToSchema, sqlx::FromRow)]
pub struct ReviewSummary {
    id: Uuid,
    revision: i64,
    prompt: String,
    state: String,
    reviewer_name: Option<String>,
    created_at: chrono::DateTime<chrono::Utc>,
    blocked: Option<String>,
    disputed: bool,
    #[sqlx(json)]
    selection: Selection,
}

impl Scope {
    async fn workspace(
        &self,
        tx: &mut Tx<'_>,
        allowed: &[Uuid],
    ) -> Result<PrivateReviewReceipt, AppError> {
        let owner = self.actor == self.owner;
        let reviewers = if owner {
            sqlx::query_as(
                "SELECT a.id,a.display_name FROM admins a
                 WHERE a.id=ANY($1) AND a.id<>$2 AND a.status='active' AND NOT a.must_change_password
                 AND (a.role='super_admin' OR EXISTS(
                     SELECT FROM admin_permission_grants g WHERE g.admin_id=a.id AND g.permission_key='words.access'
                 )) ORDER BY a.display_name,a.id"
            ).bind(allowed).bind(self.owner).fetch_all(&mut **tx).await.map_err(AppError::internal)?
        } else {
            Vec::new()
        };
        // A reviewer may discover only currently assigned submissions, never other drafts.
        let items=sqlx::query_as(
            "SELECT q.id,q.revision,q.state,q.material->>'prompt' AS prompt,
                    q.material->'selection' AS selection,q.created_at,q.blocked,a.display_name AS reviewer_name,
                    EXISTS(SELECT FROM private_practice.recommendation_feedback f
                        WHERE f.run_id=q.run_id AND f.kind='dispute' AND f.publication_id=q.publication_id
                          AND f.structure_id=q.structure_id AND f.form_id=q.form_id
                          AND EXISTS(SELECT FROM jsonb_array_elements(q.material->'distractors') d
                                     WHERE d#>>'{source,sense_id}'=f.candidate_sense_id::text
                                     AND d#>>'{source,publication_id}'=f.candidate_publication_id::text)) AS disputed
             FROM private_practice.multiselect_reviews q
             LEFT JOIN admins a ON a.id=q.reviewer_id
             WHERE q.run_id=$1 AND ($2 OR (q.reviewer_id=$3 AND q.state='submitted'))
             ORDER BY q.created_at DESC,q.id DESC"
        ).bind(&self.batch).bind(owner).bind(self.actor).fetch_all(&mut **tx).await.map_err(AppError::internal)?;
        Ok(PrivateReviewReceipt {
            owner: Some(owner),
            reviewers: Some(reviewers),
            items: Some(items),
            ..Default::default()
        })
    }
}

impl Scope {
    async fn sources(
        &self,
        tx: &mut Tx<'_>,
    ) -> Result<Vec<crate::learning_tasks::question::LearningSource>, AppError> {
        let access = repository::sources_for_owner(tx, self.student, &[self.list]).await?;
        if access.practice_run.as_ref() != Some(&self.batch) {
            return Err(denied());
        }
        access.learning_sources("AmE")
    }

    async fn record(&self, tx: &mut Tx<'_>, id: Uuid) -> Result<Record, AppError> {
        let row: Record = sqlx::query_as(
            "SELECT id,revision,state,reviewer_id,material_hash,material,proposal,review_comment,changes,
                comparison_id,(state='withdrawn' AND published_at IS NOT NULL AND emergency_scope IS NULL) AS can_escalate_withdrawal,
                CASE WHEN state='withdrawn' THEN (
                    SELECT command->>'reason' FROM private_practice.multiselect_commands
                    WHERE run_id=$1 AND command->>'action'='withdraw' AND command->>'id'=$2::uuid::text
                    ORDER BY created_at DESC,request_id DESC LIMIT 1
                ) END AS withdrawal_reason
             FROM private_practice.multiselect_reviews WHERE run_id=$1 AND id=$2",
        )
        .bind(&self.batch)
        .bind(id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(AppError::internal)?
        .ok_or_else(|| AppError::not_found("审核版本不存在"))?;
        if self.actor != self.owner
            && (row.reviewer_id != Some(self.actor) || row.state != "submitted")
        {
            return Err(denied());
        }
        Ok(row)
    }

    async fn inspect(&self, tx: &mut Tx<'_>, selection: &Selection) -> Result<Sheet, AppError> {
        let sources = self.sources(tx).await?;
        curated::inspect(tx, &sources, selection).await
    }

    async fn save(
        &self,
        tx: &mut Tx<'_>,
        selection: &Selection,
        hash: &str,
        proposal: ReviewProposal,
        previous_id: Option<Uuid>,
    ) -> Result<PrivateReviewReceipt, AppError> {
        validate_note(&proposal.coverage)?;
        validate_note(&proposal.topic)?;
        let sheet = self.inspect(tx, selection).await?;
        if sheet.hash()? != hash {
            return Err(conflict("题源已变化，请重新预检"));
        }
        validate_pairs(&sheet, &proposal.pairs)?;
        let (changes, comparison_id, supersedes) = if let Some(previous) = previous_id {
            let old = self.record(tx, previous).await?;
            if old.material.selection.target_entry_id != selection.target_entry_id
                || old.material.selection.structure_id != selection.structure_id
                || !matches!(old.state.as_str(), "returned" | "withdrawn" | "draft")
            {
                return Err(conflict("原稿已变化，请重新检查"));
            }
            let supersedes = (old.state == "draft").then_some(old.id);
            let comparison = match (supersedes, old.comparison_id) {
                (Some(_), Some(id)) => self.record(tx, id).await?,
                _ => old,
            };
            (
                Some(DbJson(ReviewChanges::between(
                    &comparison,
                    &sheet,
                    &proposal,
                ))),
                Some(comparison.id),
                supersedes,
            )
        } else {
            (None, None, None)
        };
        if let Some(existing) = self.duplicate(tx, &sheet, &proposal, previous_id).await? {
            return Ok(existing);
        }
        // The command holds the grant lock. Replacing the draft and saving its
        // successor commit together. The initial comparison stays stable.
        if let Some(id) = supersedes {
            sqlx::query(
                "UPDATE private_practice.multiselect_reviews
                         SET state='superseded',revision=revision+1 WHERE id=$1",
            )
            .bind(id)
            .execute(&mut **tx)
            .await
            .map_err(AppError::internal)?;
        }
        let id = Uuid::now_v7();
        let target = &sheet.correct[0].source;
        sqlx::query(
            "INSERT INTO private_practice.multiselect_reviews
               (id,run_id,publication_id,structure_id,form_id,author_id,material_hash,material,proposal,changes,comparison_id)
             VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)"
        ).bind(id).bind(&self.batch).bind(target.publication_id).bind(sheet.selection.structure_id)
            .bind(target.form_id).bind(self.owner).bind(hash).bind(DbJson(&sheet)).bind(DbJson(&proposal)).bind(changes).bind(comparison_id)
            .execute(&mut **tx).await.map_err(AppError::internal)?;
        Ok(self.record(tx, id).await?.receipt())
    }

    async fn transition(
        &self,
        tx: &mut Tx<'_>,
        op: &ReviewCommand,
        id: Uuid,
        revision: i64,
    ) -> Result<PrivateReviewReceipt, AppError> {
        use ReviewCommand::*;
        let mut row = self.record(tx, id).await?;
        if row.revision != revision {
            return Err(conflict("审核版本已变化，请刷新"));
        }
        if matches!(op, Approve { .. } | Return { .. }) && row.reviewer_id != Some(self.actor) {
            return Err(denied());
        }
        if matches!(op, Submit { .. } | Approve { .. } | Publish { .. }) {
            let current = self.inspect(tx, &row.material.selection).await?;
            if current != row.material.0 || current.hash()? != row.material_hash {
                return Err(conflict("发布或词典来源已变化，请重新送审"));
            }
        }
        let mut block = None;
        let next = match (op, row.state.as_str()) {
            (Submit { reviewer_id, .. }, "draft") => {
                if *reviewer_id == self.owner {
                    return Err(denied());
                }
                permissions::lock(tx, *reviewer_id)
                    .await?
                    .require("words.access")?;
                row.reviewer_id = Some(*reviewer_id);
                "submitted"
            }
            (
                Approve {
                    material_hash,
                    confirmed_pairs,
                    comment,
                    ..
                },
                "submitted",
            ) => {
                validate_note(comment)?;
                if *material_hash != row.material_hash || *confirmed_pairs != row.proposal.pairs {
                    return Err(invalid("请按冻结版本逐项确认全部依据"));
                }
                row.review_comment = Some(comment.clone());
                "approved"
            }
            (
                Return {
                    comment,
                    dispute_definition_id,
                    ..
                },
                "submitted",
            ) => {
                if let Some(definition) = dispute_definition_id {
                    self.note_candidate(tx, &row.material, *definition, FeedbackKind::Dispute)
                        .await?;
                }
                validate_note(comment)?;
                row.review_comment = Some(comment.clone());
                "returned"
            }
            (
                Publish {
                    clear_block,
                    clear_blocks,
                    clear_disputes,
                    ..
                },
                "approved",
            ) => {
                self.resolve_disputes(tx, &row, clear_disputes.unwrap_or(false))
                    .await?;
                let ids = clear_block.iter().chain(clear_blocks).copied();
                self.check_release(tx, &row, ids.collect()).await?;
                "published"
            }
            (Withdraw { scope, reason, .. }, state)
                if !matches!(state, "withdrawn" | "superseded")
                    || (row.can_escalate_withdrawal
                        && !matches!(scope, WithdrawalScope::Ordinary)) =>
            {
                validate_note(reason)?;
                row.withdrawal_reason = Some(reason.clone());
                block = match scope {
                    WithdrawalScope::Ordinary => None,
                    WithdrawalScope::Combination
                        if state == "published" || row.can_escalate_withdrawal =>
                    {
                        Some("combination")
                    }
                    WithdrawalScope::Structure
                        if state == "published" || row.can_escalate_withdrawal =>
                    {
                        Some("structure")
                    }
                    _ => return Err(invalid("只有投放过的题可紧急撤销")),
                };
                "withdrawn"
            }
            _ => return Err(conflict("当前审核状态不支持此操作")),
        };
        row.can_escalate_withdrawal = sqlx::query_scalar(
            "UPDATE private_practice.multiselect_reviews SET state=$2,revision=revision+1,
                    reviewer_id=$3,review_comment=$4,blocked=$5,
                    published_at=CASE WHEN $2='published' THEN clock_timestamp() ELSE published_at END,
                    withdrawn_at=CASE WHEN $2='withdrawn' THEN clock_timestamp() END,
                    emergency_scope=COALESCE($5,emergency_scope)
             WHERE id=$1
             RETURNING state='withdrawn' AND published_at IS NOT NULL AND emergency_scope IS NULL",
        )
        .bind(id)
        .bind(next)
        .bind(row.reviewer_id)
        .bind(&row.review_comment)
        .bind(block)
        .fetch_one(&mut **tx)
        .await
        .map_err(AppError::internal)?;
        row.revision += 1;
        row.state = next.to_string();
        Ok(row.receipt())
    }

    async fn check_release(
        &self,
        tx: &mut Tx<'_>,
        row: &Record,
        mut clear: std::collections::HashSet<Uuid>,
    ) -> Result<(), AppError> {
        let target = &row.material.correct[0].source;
        #[derive(sqlx::FromRow)]
        struct RelatedReview {
            id: Uuid,
            blocked: Option<String>,
            material: DbJson<Sheet>,
            predates_correction: Option<bool>,
        }
        let related:Vec<RelatedReview>=sqlx::query_as(
            "SELECT id,blocked,material,
                withdrawn_at < (SELECT created_at FROM private_practice.multiselect_reviews WHERE id=$5) AS predates_correction
             FROM private_practice.multiselect_reviews
             WHERE run_id=$1 AND publication_id=$2 AND structure_id=$3 AND form_id=$4
               AND (state='published' OR blocked IS NOT NULL)"
        ).bind(&self.batch).bind(target.publication_id).bind(row.material.selection.structure_id)
            .bind(target.form_id).bind(row.id).fetch_all(&mut **tx).await.map_err(AppError::internal)?;
        for RelatedReview {
            id,
            blocked,
            material: prior,
            predates_correction,
        } in related
        {
            let Some(scope) = blocked else {
                return Err(conflict("请先撤下该结构的已投放版本"));
            };
            if scope == "combination" && !prior.same_options(&row.material) {
                continue;
            }
            if !clear.remove(&id) || predates_correction != Some(true) {
                return Err(conflict("需要新的复核版本并明确解除相应撤销"));
            }
            sqlx::query("UPDATE private_practice.multiselect_reviews
                         SET blocked=NULL,emergency_cleared_at=clock_timestamp(),revision=revision+1 WHERE id=$1")
                .bind(id).execute(&mut **tx).await.map_err(AppError::internal)?;
        }
        if !clear.is_empty() {
            return Err(conflict("撤销记录和新版本不匹配"));
        }
        Ok(())
    }
}

#[utoipa::path(post,operation_id="review_private_multiselect",path="/api/v1/admin/lexicon-next/test-resources/multi-select-reviews",
    tag="admin-lexicon-next-test-fixtures",security(("bearer_auth"=[])),
    params(("X-TSZ-Test-Run"=String,Header)),request_body=ReviewCommand,
    responses((status=200,body=PrivateReviewReceipt),(status=400),(status=403),(status=404),(status=409),(status=422)))]
pub async fn command(
    State(state): State<AppState>,
    auth: AdminAuth,
    headers: HeaderMap,
    ApiJson(op): ApiJson<ReviewCommand>,
) -> Result<Json<PrivateReviewReceipt>, AppError> {
    use ReviewCommand::*;
    let (_, batch) = test_resources::scoped_write(&state, &headers, auth.subject)?;
    let batch = batch
        .filter(|_| state.test_resource_purge_enabled)
        .ok_or_else(denied)?;
    let mut tx = state.pool.begin().await.map_err(AppError::internal)?;
    permissions::lock_session(&mut tx, &auth, "words.access").await?;
    let (owner, student, list): (Uuid, Uuid, Uuid) = sqlx::query_as(
        "SELECT r.actor_id,g.student_id,g.wordlist_id FROM private_practice.grants g
         JOIN lexicon_next.test_resource_runs r USING(run_id)
         WHERE g.run_id=$1 AND private_practice.readable(g.student_id,ARRAY[g.wordlist_id])
         FOR UPDATE OF g",
    )
    .bind(&batch)
    .fetch_optional(&mut *tx)
    .await
    .map_err(AppError::internal)?
    .ok_or_else(|| AppError::not_found("当前批次没有有效的私有词表"))?;
    let active: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM private_practice.grants WHERE run_id=$1
         AND expires_at>clock_timestamp() AND stopped_at IS NULL
         AND private_practice.readable(student_id,ARRAY[wordlist_id]))",
    )
    .bind(&batch)
    .fetch_one(&mut *tx)
    .await
    .map_err(AppError::internal)?;
    if !active {
        return Err(AppError::not_found("批次已结束"));
    }
    let scope = Scope {
        batch,
        list,
        student,
        owner,
        actor: auth.subject,
    };
    if scope.actor == owner {
        permissions::lock_session(&mut tx, &auth, "words.publish").await?;
    } else if !matches!(op, Workspace | Read { .. } | Approve { .. } | Return { .. }) {
        return Err(denied());
    }
    let enabled = state.private_recommendations_enabled
        && state.private_recommendations_run_id.as_deref() == Some(scope.batch.as_str());
    if !enabled
        && matches!(
            op,
            Scan | Recommend { .. }
                | Replace { .. }
                | Feedback { .. }
                | Return {
                    dispute_definition_id: Some(_),
                    ..
                }
        )
    {
        return Err(AppError::not_found("本批次未启用题目推荐"));
    }
    let (key, change) = match &op {
        Scan => {
            let sources = scope.sources(&mut tx).await?;
            let scan = recommend::scan(&mut tx, &sources, &scope.batch).await?;
            return Ok(Json(PrivateReviewReceipt {
                scan: Some(scan),
                ..Default::default()
            }));
        }
        Recommend { target } => {
            return Ok(Json(scope.recommendations(&mut tx, target, None).await?));
        }
        Replace {
            selection,
            material_hash,
            keep_definition_id,
            excluded,
        } => {
            let target = ReviewTarget {
                target_entry_id: selection.target_entry_id,
                structure_id: selection.structure_id,
            };
            let swap = recommend::Replacement {
                selection,
                hash: material_hash,
                keep: *keep_definition_id,
                excluded,
            };
            return Ok(Json(
                scope.recommendations(&mut tx, &target, Some(swap)).await?,
            ));
        }
        Feedback { request_id, .. } => (*request_id, None),
        Workspace => {
            let allowed = &state.test_resources.as_ref().ok_or_else(denied)?.admins;
            let mut workspace = scope.workspace(&mut tx, allowed).await?;
            workspace.recommendations_enabled = Some(enabled);
            return Ok(Json(workspace));
        }
        Catalog => {
            let sources = scope.sources(&mut tx).await?;
            let candidates = curated::candidates(&mut tx, &sources).await?;
            return Ok(Json(PrivateReviewReceipt {
                candidates: Some(candidates),
                ..Default::default()
            }));
        }
        Inspect { selection } => {
            let material = scope.inspect(&mut tx, selection).await?;
            return Ok(Json(PrivateReviewReceipt {
                material_hash: Some(material.hash()?),
                material: Some(material),
                ..Default::default()
            }));
        }
        Read { id } => return Ok(Json(scope.record(&mut tx, *id).await?.receipt())),
        Save { request_id, .. } => (*request_id, None),
        Submit {
            request_id,
            id,
            revision,
            ..
        }
        | Approve {
            request_id,
            id,
            revision,
            ..
        }
        | Return {
            request_id,
            id,
            revision,
            ..
        }
        | Publish {
            request_id,
            id,
            revision,
            ..
        }
        | Withdraw {
            request_id,
            id,
            revision,
            ..
        } => (*request_id, Some((*id, *revision))),
    };
    if key.is_nil() {
        return Err(invalid("请求标识不能为空"));
    }
    let hash = crate::platform::hash_json(&op)?;
    let previous: Option<(Vec<u8>, DbJson<PrivateReviewReceipt>)> = sqlx::query_as(
        "SELECT request_hash,receipt FROM private_practice.multiselect_commands
         WHERE run_id=$1 AND actor_id=$2 AND request_id=$3",
    )
    .bind(&scope.batch)
    .bind(scope.actor)
    .bind(key)
    .fetch_optional(&mut *tx)
    .await
    .map_err(AppError::internal)?;
    if let Some((old, receipt)) = previous {
        if old != hash {
            return Err(conflict("同一请求标识对应了不同内容"));
        }
        return Ok(Json(receipt.0));
    }
    if let Submit { reviewer_id, .. } = &op
        && !state
            .test_resources
            .as_ref()
            .is_some_and(|c| c.admins.contains(reviewer_id))
    {
        return Err(denied());
    }
    let receipt = match (&op, change) {
        (
            Feedback {
                target,
                kind,
                selection,
                definition_id,
                material_hash,
                ..
            },
            None,
        ) => {
            scope
                .feedback(
                    &mut tx,
                    target,
                    *kind,
                    selection.as_ref(),
                    *definition_id,
                    material_hash.as_deref(),
                )
                .await?;
            PrivateReviewReceipt {
                recorded: Some(true),
                ..Default::default()
            }
        }
        (
            Save {
                selection,
                material_hash,
                coverage,
                previous_id,
                topic,
                pairs,
                ..
            },
            None,
        ) => {
            let proposal = ReviewProposal {
                coverage: coverage.clone(),
                topic: topic.clone(),
                pairs: pairs.clone(),
            };
            scope
                .save(&mut tx, selection, material_hash, proposal, *previous_id)
                .await?
        }
        (_, Some((id, revision))) => scope.transition(&mut tx, &op, id, revision).await?,
        _ => unreachable!(),
    };
    let inserted=sqlx::query(
        "INSERT INTO private_practice.multiselect_commands(run_id,actor_id,request_id,request_hash,command,receipt)
         SELECT run_id,$2,$3,$4,$5,$6 FROM private_practice.grants
         WHERE run_id=$1 AND stopped_at IS NULL AND expires_at>clock_timestamp()"
    ).bind(&scope.batch).bind(scope.actor).bind(key).bind(hash).bind(DbJson(&op)).bind(DbJson(&receipt))
        .execute(&mut *tx).await.map_err(AppError::internal)?;
    if inserted.rows_affected() != 1 {
        return Err(conflict("批次已结束"));
    }
    tx.commit().await.map_err(AppError::internal)?;
    Ok(Json(receipt))
}
