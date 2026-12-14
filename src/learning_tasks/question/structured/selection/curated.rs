//! Scoped whole-question review. All source rows are projected again by the server.
//! Review can establish a distinction, never override an observed conflict.
use super::*;
use crate::learning_tasks::repository::{self, invalid};
use crate::question_bank::semantics::DictionarySenseId;
use chrono::{DateTime, Utc};
use sqlx::types::Json;
use utoipa::ToSchema;
pub(crate) mod recommend;

#[derive(Clone, Debug, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Selection {
    pub target_entry_id: Uuid,
    pub structure_id: Uuid,
    #[schema(min_items = 2, max_items = 2)]
    pub distractor_definition_ids: Vec<Uuid>,
}

#[derive(Clone, Debug, Serialize, Deserialize, ToSchema)]
pub(crate) struct ReviewCandidate {
    source: QuestionSource,
    spelling: String,
    definition: String,
    structure_id: Option<Uuid>,
    structure_text: Option<String>,
    distractor: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
pub(crate) struct ReviewOption {
    pub source: QuestionSource,
    spelling: String,
    definition: String,
    level: String,
    fingerprint: String,
    dictionary_sense: DictionarySenseId,
    dataset_version: String,
    source_locator: String,
    translations: Vec<String>,
    glosses: Vec<String>,
    synset: Option<String>,
    synset_gloss: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
pub(crate) struct Sheet {
    pub selection: Selection,
    prompt: String,
    start: usize,
    end: usize,
    pub correct: Vec<ReviewOption>,
    pub distractors: Vec<ReviewOption>,
    pub catalog_revision: Vec<u8>,
    formal_revision: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Stamp {
    id: Uuid,
    hash: String,
}

impl Sheet {
    pub(crate) fn same_options(&self, other: &Self) -> bool {
        let sources = |sheet: &Self| {
            sheet
                .correct
                .iter()
                .chain(&sheet.distractors)
                .map(|o| o.source.clone())
                .collect::<HashSet<_>>()
        };
        sources(self) == sources(other)
    }

    pub fn hash(&self) -> Result<String, AppError> {
        Ok(crate::platform::hash_json(self)?
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect())
    }

    fn snapshot(&self, stamp: Stamp) -> MultiSelectSnapshot {
        let mut evidence = MultiSelectEvidence {
            reviewed: Some(stamp),
            catalog_revision: self.catalog_revision.clone(),
            formal_revision: self.formal_revision.clone(),
            target_readings: self
                .correct
                .iter()
                .filter_map(|o| o.synset.clone())
                .collect(),
            options: BTreeMap::new(),
        };
        let mut options = vec![];
        for (correct, rows) in [(true, &self.correct), (false, &self.distractors)] {
            for row in rows {
                let id = row.source.definition_id;
                evidence.options.insert(
                    id,
                    OptionEvidence {
                        dictionary_sense: row.dictionary_sense.clone(),
                        synset: row.synset.clone(),
                    },
                );
                options.push(MultiSelectOption {
                    source: row.source.clone(),
                    definition: row.definition.clone(),
                    correct,
                    option_id: id.to_string(),
                });
            }
        }
        MultiSelectSnapshot {
            list_scoped: false,
            structure_id: self.selection.structure_id,
            prompt: self.prompt.clone(),
            highlight_start: self.start,
            highlight_end: self.end,
            options,
            evidence: Some(evidence),
        }
    }
}

fn context() -> LearningContext {
    LearningContext {
        cefr_level: "B1".into(),
        english_variant: "AmE".into(),
    }
}

pub(crate) async fn candidates(
    tx: &mut Tx<'_>,
    sources: &[LearningSource],
) -> Result<Vec<ReviewCandidate>, AppError> {
    let ctx = context();
    let materials = load_materials(sources, &ctx);
    let catalog = Catalogue::load(tx, &materials, &[], &ctx, true).await?;
    let mut rows = BTreeMap::new();
    let regular: HashSet<_> = catalog.rows.iter().map(|row| &row.source).collect();
    for row in catalog.positives.values().chain(&catalog.rows) {
        let s = &row.source;
        let Some(m) = materials.get(&(s.entry_id, s.pos_id, s.sense_id)) else {
            continue;
        };
        if row.part_of_speech != "noun"
            || !within_level(&row.level, "B1")
            || !within_level(&m.sense.level, "B1")
        {
            continue;
        }
        let Some(clue) = m.clues.iter().find(|c| c.id == s.definition_id) else {
            continue;
        };
        rows.insert(
            row.candidate_ref.clone(),
            ReviewCandidate {
                source: s.clone(),
                spelling: row.spelling.clone(),
                definition: row.definition.clone(),
                structure_id: clue.structure,
                structure_text: clue
                    .structure
                    .and_then(|id| frame(m, id, Dialect::Us))
                    .filter(|f| f.form == s.form_id)
                    .map(|f| f.text.to_owned()),
                distractor: regular.contains(s),
            },
        );
    }
    Ok(rows.into_values().collect())
}

pub(crate) async fn inspect(
    tx: &mut Tx<'_>,
    sources: &[LearningSource],
    selection: &Selection,
) -> Result<Sheet, AppError> {
    let ctx = context();
    let materials = load_materials(sources, &ctx);
    let mut catalog = Catalogue::load(tx, &materials, &[], &ctx, true).await?;
    let target = materials
        .values()
        .find(|m| {
            m.entry == selection.target_entry_id
                && m.clues
                    .iter()
                    .any(|c| c.structure == Some(selection.structure_id))
        })
        .ok_or_else(|| invalid("目标结构不属于该批次的已发布释义"))?;
    let sheet = build_sheet(tx, &mut catalog, target, &materials, selection).await?;
    if review::evidence_revision(tx, catalog.contrast.revision()).await?
        != catalog.evidence_revision
    {
        return Err(repository::conflict("词典来源已变化，请重新检查"));
    }
    sheet.map_err(invalid)
}

// Reuse this check for inspection, approval, release and strict learner preview.
async fn build_sheet(
    tx: &mut Tx<'_>,
    catalog: &mut Catalogue,
    target: &Material<'_>,
    materials: &HashMap<(Uuid, Uuid, Uuid), Material<'_>>,
    selection: &Selection,
) -> Result<Result<Sheet, &'static str>, AppError> {
    let Some(frame) = frame(target, selection.structure_id, Dialect::Us) else {
        return Ok(Err("目标结构没有唯一可用的中性词形"));
    };
    let mut correct = positives(catalog, target, &frame, "B1");
    correct.sort_by_key(|r| r.source.definition_id);
    if target.pos.pos != "noun"
        || correct.len() != 2
        || selection.distractor_definition_ids.len() != 2
    {
        return Ok(Err("需要同一名词结构的两个独立义项和两个干扰项"));
    }
    let mut wrong = vec![];
    for id in &selection.distractor_definition_ids {
        let mut matching = catalog.rows.iter().filter(|r| {
            r.source.definition_id == *id
                && r.source.entry_id != target.entry
                && catalog.local.contains(&r.source.entry_id)
                && r.part_of_speech == "noun"
                && within_level(&r.level, "B1")
        });
        let Some(row) = matching.next() else {
            return Ok(Err("干扰项不在同批合格名词中"));
        };
        if matching.next().is_some() {
            return Ok(Err("干扰项对应多个词形"));
        }
        let source = &row.source;
        if !materials
            .get(&(source.entry_id, source.pos_id, source.sense_id))
            .is_some_and(|m| {
                m.publication == source.publication_id && within_level(&m.sense.level, "B1")
            })
        {
            return Ok(Err("干扰项词义超过等级或不在词表中"));
        }
        wrong.push(row.clone());
    }
    if wrong[0].source.entry_id == wrong[1].source.entry_id {
        return Ok(Err("两个干扰项必须来自不同词条"));
    }
    catalog.prepare_evidence(tx, &correct, true).await?;
    catalog.prepare_evidence(tx, &wrong, false).await?;
    catalog.contrast.prepare(tx, &correct).await?;
    catalog.contrast.prepare(tx, &wrong).await?;
    let mut sheet = match verify(catalog, target, &frame, selection, &correct, &wrong) {
        Ok(sheet) => sheet,
        Err(reason) => return Ok(Err(reason)),
    };
    if !attach_sources(tx, &mut sheet).await? {
        return Ok(Err("当前词典缺少读法来源"));
    }
    Ok(Ok(sheet))
}

async fn attach_sources(tx: &mut Tx<'_>, sheet: &mut Sheet) -> Result<bool, AppError> {
    let keys: Vec<_> = sheet
        .correct
        .iter()
        .chain(&sheet.distractors)
        .map(|o| o.dictionary_sense.source_key.clone())
        .collect();
    let sources: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT c.source_key,d.version,c.source_locator FROM dictionary.entry_contents c
         JOIN dictionary.datasets d ON d.id=c.dataset_id
         WHERE d.status='active' AND c.source_key=ANY($1)",
    )
    .bind(keys)
    .fetch_all(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    for option in sheet.correct.iter_mut().chain(&mut sheet.distractors) {
        let Some((_, version, locator)) = sources
            .iter()
            .find(|(key, _, _)| key == &option.dictionary_sense.source_key)
        else {
            return Ok(false);
        };
        if locator.trim().is_empty() {
            return Ok(false);
        }
        option.dataset_version.clone_from(version);
        option.source_locator.clone_from(locator);
    }
    Ok(true)
}

fn verify(
    catalog: &Catalogue,
    target: &Material<'_>,
    frame: &Frame<'_>,
    selection: &Selection,
    correct: &[QuestionCandidate],
    wrong: &[QuestionCandidate],
) -> Result<Sheet, &'static str> {
    validate_positives(catalog, target, frame, correct, Dialect::Us)
        .map_err(|_| "正项有重叠、超等级或未覆盖的发布义项")?;
    if correct[0].accepted_spellings != correct[1].accepted_spellings {
        return Err("正项的词典拼写范围不一致");
    }
    let mut correct_options = vec![];
    let mut distractors = vec![];
    for (rows, semantics, out) in [
        (correct, &catalog.positive_semantics, &mut correct_options),
        (wrong, &catalog.distractor_semantics, &mut distractors),
    ] {
        for row in rows {
            let ev = &semantics.evidence[&row.accepted_spellings];
            let terms = catalog.terms(row);
            let (dictionary_sense, translations, glosses) = ev
                .review_reading(row, terms)
                .ok_or("所选释义无法唯一对应当前词典读法")?;
            let formal = catalog.contrast.unique_alignment(row, ev, terms)?;
            out.push(ReviewOption {
                source: row.source.clone(),
                spelling: row.spelling.clone(),
                definition: row.definition.clone(),
                level: row.level.clone(),
                fingerprint: row.content_fingerprint.clone(),
                dictionary_sense,
                dataset_version: String::new(),
                source_locator: String::new(),
                translations,
                glosses,
                synset: formal.as_ref().map(|r| r.id.clone()),
                synset_gloss: formal.as_ref().map(|r| r.gloss().to_owned()),
            });
        }
    }
    for row in correct {
        let ev = &catalog.positive_semantics.evidence[&row.accepted_spellings];
        if ev.complete_labels("noun").is_none_or(|it| it.count() != 2)
            || correct_options[0].dictionary_sense == correct_options[1].dictionary_sense
        {
            return Err("目标词典还有未覆盖读法或跳转");
        }
    }
    // For an installed projection, a single missing crosswalk can be proposed by
    // elimination only if exactly one pairing remains for independent review.
    let known = catalog.contrast.readings(&correct[0]);
    if catalog.contrast.revision().is_some() {
        if known.len() != 2 || known[0].compare(&known[1]) == contrast::Relation::Overlap {
            return Err("正式词义重叠或无法完整覆盖");
        }
        let unmatched: Vec<_> = known
            .iter()
            .filter(|r| {
                !correct_options
                    .iter()
                    .any(|o| o.synset.as_ref() == Some(&r.id))
            })
            .collect();
        match unmatched.as_slice() {
            [] => {}
            [reading] => {
                let row = correct_options
                    .iter_mut()
                    .find(|o| o.synset.is_none())
                    .ok_or("正项对应同一正式读法")?;
                row.synset = Some(reading.id.clone());
                row.synset_gloss = Some(reading.gloss().to_owned());
            }
            _ => return Err("存在多个未对齐的正式读法"),
        }
    }
    for (i, row) in wrong.iter().enumerate() {
        let ev = &catalog.distractor_semantics.evidence[&row.accepted_spellings];
        let readings = catalog.contrast.readings(row);
        for other in correct.iter().chain(&wrong[..i]) {
            let other_ev = if other.source.entry_id == target.entry {
                &catalog.positive_semantics.evidence[&other.accepted_spellings]
            } else {
                &catalog.distractor_semantics.evidence[&other.accepted_spellings]
            };
            if conflicts(row, other)
                || catalog.equivalent_labels(row, other)
                || catalog.synonyms(row, other)
                || ev.conflicts(other_ev, row, other)
                || other_ev.conflicts(ev, other, row)
                || catalog.contrast.readings(other).iter().any(|a| {
                    readings
                        .iter()
                        .any(|b| a.compare(b) == contrast::Relation::Overlap)
                })
            {
                return Err("选项之间存在已知的词义或词条冲突");
            }
        }
    }
    Ok(Sheet {
        selection: selection.clone(),
        prompt: frame.text.to_owned(),
        start: frame.start,
        end: frame.end,
        correct: correct_options,
        distractors,
        catalog_revision: catalog.evidence_revision.clone(),
        formal_revision: catalog.contrast.revision().map(str::to_owned),
    })
}

#[derive(sqlx::FromRow)]
struct Release {
    id: Uuid,
    material: Json<Sheet>,
    material_hash: String,
    blocked: Option<String>,
    state: String,
    emergency_scope: Option<String>,
    emergency_cleared_at: Option<DateTime<Utc>>,
}

#[derive(Default)]
pub(crate) struct Policy {
    releases: Vec<Release>,
    current_revision: Vec<u8>,
    feedback: Vec<recommend::FeedbackRow>,
}

impl Policy {
    // Student transactions already hold a shared grant lock. Admin changes take
    // the exclusive lock so withdrawal serializes with issuance and first answer.
    pub(crate) async fn load(tx: &mut Tx<'_>) -> Result<Self, AppError> {
        let releases: Vec<Release> = sqlx::query_as(
            "SELECT id,material,material_hash,blocked,state,emergency_scope,emergency_cleared_at
             FROM private_practice.multiselect_reviews
             WHERE run_id=nullif(current_setting('tsz.practice_run',true),'')
               AND (state='published' OR emergency_scope IS NOT NULL) ORDER BY id",
        )
        .fetch_all(&mut **tx)
        .await
        .map_err(AppError::internal)?;
        let feedback = recommend::feedback(tx).await?;
        if releases.is_empty() {
            return Ok(Self {
                feedback,
                ..Default::default()
            });
        }
        let contrast = contrast::Contrast::open(tx).await?;
        let current_revision = review::evidence_revision(tx, contrast.revision()).await?;
        Ok(Self {
            releases,
            current_revision,
            feedback,
        })
    }

    pub(crate) fn allows_existing(
        &self,
        snapshot: &MultiSelectSnapshot,
        started_at: DateTime<Utc>,
    ) -> bool {
        self.permits(snapshot, false, Some(started_at))
    }

    pub(crate) fn allows(&self, snapshot: &MultiSelectSnapshot, new_use: bool) -> bool {
        self.permits(snapshot, new_use, None)
    }

    fn permits(
        &self,
        snapshot: &MultiSelectSnapshot,
        new_use: bool,
        started_at: Option<DateTime<Utc>>,
    ) -> bool {
        if new_use && self.feedback.iter().any(|issue| issue.disputes(snapshot)) {
            return false;
        }
        let proof = snapshot.evidence.as_ref().and_then(|e| e.reviewed.as_ref());
        let mut released = proof.is_none() || !new_use;
        for record in &self.releases {
            let sheet = &record.material;
            let Some(first) = sheet.correct.first() else {
                return false;
            };
            if sheet.selection.structure_id != snapshot.structure_id
                || !snapshot.options.iter().any(|o| {
                    o.correct
                        && o.source.publication_id == first.source.publication_id
                        && o.source.form_id == first.source.form_id
                })
            {
                continue;
            }
            let block = record.blocked.as_deref().or_else(|| {
                // A correction only reopens issuance. Earlier runs must not
                // regain unused questions which were withdrawn in an emergency.
                (record
                    .emergency_cleared_at
                    .zip(started_at)
                    .is_some_and(|(cleared, start)| start <= cleared))
                .then_some(record.emergency_scope.as_deref())
                .flatten()
            });
            if block == Some("structure") {
                return false;
            }
            let same = snapshot.options.len() == sheet.correct.len() + sheet.distractors.len()
                && sheet
                    .correct
                    .iter()
                    .chain(&sheet.distractors)
                    .all(|o| snapshot.options.iter().any(|r| r.source == o.source));
            if same && block.is_some() {
                return false;
            }
            if same
                && record.state == "published"
                && sheet.catalog_revision == self.current_revision
                && proof.is_some_and(|s| s.id == record.id && s.hash == record.material_hash)
            {
                released = true;
            }
        }
        released
    }

    pub(in crate::learning_tasks::question::structured) async fn fallback(
        &self,
        tx: &mut Tx<'_>,
        catalog: &mut Catalogue,
        material: &Material<'_>,
        materials: &HashMap<(Uuid, Uuid, Uuid), Material<'_>>,
    ) -> Result<Option<MultiSelectSnapshot>, AppError> {
        for row in &self.releases {
            let sheet = &row.material;
            if row.state != "published"
                || sheet.selection.target_entry_id != material.entry
                || !sheet
                    .correct
                    .iter()
                    .any(|c| c.source.sense_id == material.sense.id)
                || sheet.catalog_revision != catalog.evidence_revision
            {
                continue;
            }
            let Ok(current) =
                build_sheet(tx, catalog, material, materials, &sheet.selection).await?
            else {
                continue;
            };
            if current != sheet.0 || current.hash()? != row.material_hash {
                continue;
            }
            let snapshot = current.snapshot(Stamp {
                id: row.id,
                hash: row.material_hash.clone(),
            });
            if snapshot.valid() && self.allows(&snapshot, true) {
                return Ok(Some(snapshot));
            }
        }
        Ok(None)
    }
}
