use super::*;

#[derive(Serialize, Deserialize, ToSchema, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum FeedbackKind {
    Defer,
    Resume,
    Dispute,
    Unrelated,
}

#[derive(Serialize, Deserialize, ToSchema)]
pub(super) struct ReviewChanges {
    coverage: bool,
    topic: bool,
    pairs: Vec<usize>,
}

impl ReviewChanges {
    pub(super) fn between(old: &Record, current: &Sheet, proposal: &ReviewProposal) -> Self {
        let same_target = old.material.correct == current.correct
            && old.material.catalog_revision == current.catalog_revision;
        let pairs = proposal
            .pairs
            .iter()
            .enumerate()
            .filter_map(|(index, pair)| {
                let retained = current.distractors.iter().any(|option| {
                    option.source.definition_id == pair.distractor_definition_id
                        && old.material.distractors.contains(option)
                });
                (!same_target || !retained || !old.proposal.pairs.contains(pair)).then_some(index)
            })
            .collect();
        Self {
            coverage: !same_target || proposal.coverage != old.proposal.coverage,
            topic: !same_target
                || !current.same_options(&old.material)
                || proposal.topic != old.proposal.topic,
            pairs,
        }
    }
}

impl Scope {
    pub(super) async fn recommendations(
        &self,
        tx: &mut Tx<'_>,
        target: &ReviewTarget,
        change: Option<recommend::Replacement<'_>>,
    ) -> Result<PrivateReviewReceipt, AppError> {
        let sources = self.sources(tx).await?;
        let result = recommend::recommend(tx, &sources, target, change).await?;
        Ok(PrivateReviewReceipt {
            suggestions: Some(result.suggestions),
            rejections: Some(result.rejections),
            ..Default::default()
        })
    }

    pub(super) async fn feedback(
        &self,
        tx: &mut Tx<'_>,
        target: &ReviewTarget,
        kind: FeedbackKind,
        selection: Option<&Selection>,
        id: Option<Uuid>,
        hash: Option<&str>,
    ) -> Result<(), AppError> {
        if let (Some(selection), Some(id), Some(hash)) = (selection, id, hash) {
            if target.target_entry_id != selection.target_entry_id
                || target.structure_id != selection.structure_id
                || !matches!(kind, FeedbackKind::Dispute | FeedbackKind::Unrelated)
            {
                return Err(invalid("反馈与题源不匹配"));
            }
            let sheet = self.inspect(tx, selection).await?;
            if sheet.hash()? != hash {
                return Err(conflict("反馈材料已过期"));
            }
            return self.note_candidate(tx, &sheet, id, kind).await;
        }
        if selection.is_some() || id.is_some() || hash.is_some() {
            return Err(invalid("候选反馈需要完整题源"));
        }
        let sources = self.sources(tx).await?;
        let (publication, form) = recommend::frame_identity(&sources, target)?;
        let statement=match kind {
            FeedbackKind::Defer=>"INSERT INTO private_practice.recommendation_feedback
                (run_id,publication_id,structure_id,form_id,kind) VALUES($1,$2,$3,$4,'defer') ON CONFLICT DO NOTHING",
            FeedbackKind::Resume=>"DELETE FROM private_practice.recommendation_feedback
                WHERE run_id=$1 AND publication_id=$2 AND structure_id=$3 AND form_id=$4 AND kind='defer'",
            _=>return Err(invalid("请指定候选释义")),
        };
        sqlx::query(statement)
            .bind(&self.batch)
            .bind(publication)
            .bind(target.structure_id)
            .bind(form)
            .execute(&mut **tx)
            .await
            .map_err(AppError::internal)?;
        Ok(())
    }

    pub(super) async fn note_candidate(
        &self,
        tx: &mut Tx<'_>,
        sheet: &Sheet,
        id: Uuid,
        kind: FeedbackKind,
    ) -> Result<(), AppError> {
        let target = &sheet.correct[0].source;
        let candidate = &sheet
            .distractors
            .iter()
            .find(|o| o.source.definition_id == id)
            .ok_or_else(|| invalid("请指定本题的干扰项"))?
            .source;
        // Replacing a partner or reporting a weak topic must never remove a semantic hold.
        sqlx::query(
            "INSERT INTO private_practice.recommendation_feedback AS f
             (run_id,publication_id,structure_id,form_id,candidate_publication_id,candidate_sense_id,kind)
             VALUES($1,$2,$3,$4,$5,$6,$7)
             ON CONFLICT(run_id,publication_id,structure_id,form_id,candidate_publication_id,candidate_sense_id)
             DO UPDATE SET kind='dispute',created_at=clock_timestamp()
             WHERE excluded.kind='dispute'"
        ).bind(&self.batch).bind(target.publication_id).bind(sheet.selection.structure_id).bind(target.form_id)
         .bind(candidate.publication_id).bind(candidate.sense_id)
         .bind(if kind==FeedbackKind::Dispute{"dispute"}else{"unrelated"})
         .execute(&mut **tx).await.map_err(AppError::internal)?;
        Ok(())
    }

    pub(super) async fn resolve_disputes(
        &self,
        tx: &mut Tx<'_>,
        record: &Record,
        clear: bool,
    ) -> Result<(), AppError> {
        let mut removed = false;
        for option in &record.material.distractors {
            let row:Option<bool>=sqlx::query_scalar(
                "SELECT f.created_at<q.created_at FROM private_practice.multiselect_reviews q
                 JOIN private_practice.recommendation_feedback f USING(run_id,publication_id,structure_id,form_id)
                 WHERE q.id=$1 AND f.kind='dispute' AND f.candidate_publication_id=$2 AND f.candidate_sense_id=$3"
            ).bind(record.id).bind(option.source.publication_id).bind(option.source.sense_id)
             .fetch_optional(&mut **tx).await.map_err(AppError::internal)?;
            if let Some(predates) = row {
                if !clear || !predates {
                    return Err(conflict("候选存在争议，请另存新版并独立复核后显式解除"));
                }
                sqlx::query(
                    "DELETE FROM private_practice.recommendation_feedback f USING private_practice.multiselect_reviews q
                     WHERE q.id=$1 AND f.run_id=q.run_id AND f.publication_id=q.publication_id
                     AND f.structure_id=q.structure_id AND f.form_id=q.form_id AND f.kind='dispute'
                     AND f.candidate_publication_id=$2 AND f.candidate_sense_id=$3"
                ).bind(record.id).bind(option.source.publication_id).bind(option.source.sense_id)
                 .execute(&mut **tx).await.map_err(AppError::internal)?;
                removed = true;
            }
        }
        if clear && !removed {
            return Err(conflict("争议状态已变化，请刷新"));
        }
        Ok(())
    }

    // The grant is locked by the command handler, including concurrent saves
    // with distinct request IDs from two open tabs.
    pub(super) async fn duplicate(
        &self,
        tx: &mut Tx<'_>,
        sheet: &Sheet,
        proposal: &ReviewProposal,
        previous: Option<Uuid>,
    ) -> Result<Option<PrivateReviewReceipt>, AppError> {
        #[derive(sqlx::FromRow)]
        struct Draft {
            id: Uuid,
            material: DbJson<Sheet>,
            proposal: DbJson<ReviewProposal>,
        }
        let current: Vec<Draft> = sqlx::query_as(
            "SELECT id,material,proposal FROM private_practice.multiselect_reviews
             WHERE run_id=$1 AND publication_id=$2 AND structure_id=$3 AND form_id=$4
             AND state IN ('draft','submitted','approved') ORDER BY created_at DESC",
        )
        .bind(&self.batch)
        .bind(sheet.correct[0].source.publication_id)
        .bind(sheet.selection.structure_id)
        .bind(sheet.correct[0].source.form_id)
        .fetch_all(&mut **tx)
        .await
        .map_err(AppError::internal)?;
        for draft in current {
            if draft.material.same_options(sheet)
                && draft.material.catalog_revision == sheet.catalog_revision
            {
                if draft.proposal.0 == *proposal {
                    return Ok(Some(self.record(tx, draft.id).await?.receipt()));
                }
                if Some(draft.id) != previous {
                    return Err(conflict("相同题源已有草稿或审核版本，请返回列表查看"));
                }
            }
        }
        Ok(None)
    }
}
