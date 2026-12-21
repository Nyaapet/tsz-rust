//! Cross-process cache. No list bindings, cycle IDs, learner settings other
//! than public language parameters, or finalized answer snapshots.
use super::*;
use crate::question_bank::{
    algorithm,
    dto::QuestionCandidate,
    learning::{Draws, public_snapshot},
};

impl PublicKey {
    pub(in crate::learning_tasks::plans) fn new(
        stamp: &Stamp,
        input: &PreviewLearningPlan,
    ) -> Self {
        Self {
            catalogue: stamp.catalogue.clone(),
            level: stamp.level.clone(),
            accent: stamp.accent.clone(),
            meaning: input.question_type.as_deref()
                == Some(crate::question_bank::learning::CHOICE_EN_TO_ZH),
        }
    }

    fn slot(&self, target: &QuestionCandidate) -> Result<Vec<u8>, AppError> {
        crate::platform::hash_json(&(
            "public-draw-v1",
            STRATEGY_VERSION,
            &self.level,
            &self.accent,
            self.meaning,
            &target.source,
        ))
    }

    pub(in crate::learning_tasks::plans) async fn save<'a, 'e>(
        &self,
        db: impl sqlx::PgExecutor<'e>,
        choices: impl Iterator<Item = &'a ChoiceSnapshot>,
    ) -> Result<(), AppError> {
        let mut rows = std::collections::BTreeMap::new();
        for choice in choices {
            if choice.deferred && choice.strategy_version.as_deref() == Some(STRATEGY_VERSION) {
                rows.insert(
                    self.slot(&choice.content.target)?,
                    serde_json::to_vec(&(&choice.content, &choice.supplemental_entries))
                        .map_err(AppError::internal)?,
                );
            }
        }
        if rows.is_empty() {
            return Ok(());
        }
        let (slots, values): (Vec<_>, Vec<_>) = rows.into_iter().unzip();
        sqlx::query("INSERT INTO learning_source.public_choice_draws AS d(slot,catalogue,material)
            SELECT slot,$3::text::numeric,material FROM unnest($1::bytea[],$2::bytea[]) x(slot,material)
            ORDER BY slot ON CONFLICT(slot) DO UPDATE SET catalogue=excluded.catalogue,material=excluded.material
            WHERE d.catalogue < excluded.catalogue OR (d.catalogue=excluded.catalogue AND d.material<>excluded.material)")
            .bind(slots).bind(values).bind(&self.catalogue).execute(db).await.map_err(AppError::internal)?;
        Ok(())
    }

    async fn read(
        &self,
        tx: &mut Tx<'_>,
        missing: &mut std::collections::BTreeMap<Vec<u8>, &QuestionCandidate>,
        draws: &Draws,
    ) -> Result<(), AppError> {
        let rows:Vec<(Vec<u8>,Vec<u8>)>=sqlx::query_as("SELECT slot,material FROM learning_source.public_choice_draws WHERE slot=ANY($1) AND catalogue=$2::text::numeric")
            .bind(missing.keys().cloned().collect::<Vec<_>>()).bind(&self.catalogue).fetch_all(&mut **tx).await.map_err(AppError::internal)?;
        for (slot, data) in rows {
            let Ok((content, supplemental)) = serde_json::from_slice(&data) else {
                continue;
            };
            let draw = public_snapshot(content, true, supplemental)?;
            if missing
                .get(&slot)
                .is_some_and(|target| **target == draw.content.target)
                && draw.content.question_level == self.level
                && draw.content.answer_profile == self.accent
            {
                missing.remove(&slot);
                draws.remember(Arc::new(draw));
            }
        }
        Ok(())
    }

    pub(super) async fn recover(
        &self,
        tx: &mut Tx<'_>,
        targets: &[QuestionCandidate],
        draws: &Draws,
    ) -> Result<(), AppError> {
        let mut missing = std::collections::BTreeMap::new();
        for t in targets {
            if draws.prepared(t).is_none() {
                missing.insert(self.slot(t)?, t);
            }
        }
        if missing.is_empty() {
            return Ok(());
        }
        self.read(tx, &mut missing, draws).await?;
        if missing.is_empty() {
            return Ok(());
        }
        // Only actual misses take locks. Order globally, then check again:
        // a concurrent start on another instance may have filled these slots.
        sqlx::query("SELECT pg_advisory_xact_lock(k) FROM (SELECT DISTINCT hashtextextended(encode(slot,'hex'), 71937) AS k FROM unnest($1::bytea[]) slot ORDER BY k) ordered")
            .bind(missing.keys().cloned().collect::<Vec<_>>()).execute(&mut **tx).await.map_err(AppError::internal)?;
        self.read(tx, &mut missing, draws).await?;
        if missing.is_empty() {
            return Ok(());
        }
        let mut pool = algorithm::Pool::load(tx, &self.level, &self.accent).await?;
        pool.load_equivalents(tx, missing.values().map(|t| t.source.publication_id))
            .await?;
        let mut fresh = Vec::new();
        for target in missing.values() {
            if let Some(content) = pool
                .content(tx, target, &self.level, true, self.meaning)
                .await?
            {
                fresh.push(public_snapshot(
                    content,
                    true,
                    pool.supplemental_entries.clone(),
                )?);
            }
        }
        if catalogue_version(tx).await? == self.catalogue {
            self.save(&mut **tx, fresh.iter()).await?;
            for draw in fresh {
                draws.remember(Arc::new(draw));
            }
        }
        Ok(())
    }
}
