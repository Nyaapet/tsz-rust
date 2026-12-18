//! Read-only recommendations. Semantic or topical hints never grant issuance.
use super::*;
use crate::learning_tasks::repository::conflict;
use std::cmp::Reverse;

#[derive(Clone, Debug, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReviewTarget {
    pub target_entry_id: Uuid,
    pub structure_id: Uuid,
}

#[derive(Serialize, Deserialize, ToSchema)]
pub(crate) struct ReviewTask {
    target: ReviewTarget,
    prompt: String,
    definitions: Vec<String>,
}

#[derive(Serialize, Deserialize, ToSchema, Default)]
pub(crate) struct ReviewScan {
    entry_count: usize,
    unit_count: usize,
    eligible_count: usize,
    automatic_count: usize,
    reviewed_count: usize,
    existing_count: usize,
    work_seconds: i64,
    tasks: Vec<ReviewTask>,
    deferred: Vec<ReviewTask>,
    gaps: BTreeMap<String, usize>,
}

#[derive(Serialize, Deserialize, ToSchema)]
pub(crate) struct SuggestedQuestion {
    material: Sheet,
    material_hash: String,
    coverage: String,
    topic: Option<String>,
    signals: Vec<String>,
}

#[derive(sqlx::FromRow)]
pub(crate) struct FeedbackRow {
    publication_id: Uuid,
    structure_id: Uuid,
    form_id: Uuid,
    candidate_publication_id: Option<Uuid>,
    candidate_sense_id: Option<Uuid>,
    kind: String,
}

impl FeedbackRow {
    fn matches(&self, target: &QuestionSource, structure: Uuid) -> bool {
        self.publication_id == target.publication_id
            && self.structure_id == structure
            && self.form_id == target.form_id
    }
    fn candidate(&self, other: &QuestionSource) -> bool {
        self.candidate_publication_id == Some(other.publication_id)
            && self.candidate_sense_id == Some(other.sense_id)
    }
    pub(super) fn disputes(&self, snapshot: &MultiSelectSnapshot) -> bool {
        self.kind == "dispute"
            && snapshot
                .options
                .iter()
                .any(|o| o.correct && self.matches(&o.source, snapshot.structure_id))
            && snapshot
                .options
                .iter()
                .any(|o| !o.correct && self.candidate(&o.source))
    }
}

pub(super) async fn feedback(tx: &mut Tx<'_>) -> Result<Vec<FeedbackRow>, AppError> {
    sqlx::query_as("SELECT publication_id,structure_id,form_id,candidate_publication_id,candidate_sense_id,kind
        FROM private_practice.recommendation_feedback WHERE run_id=nullif(current_setting('tsz.practice_run',true),'')")
        .fetch_all(&mut **tx).await.map_err(AppError::internal)
}

fn count(counts: &mut BTreeMap<String, usize>, reason: &str) {
    *counts.entry(reason.to_owned()).or_default() += 1;
}

pub(crate) async fn scan(
    tx: &mut Tx<'_>,
    sources: &[LearningSource],
    batch: &str,
) -> Result<ReviewScan, AppError> {
    let ctx = context();
    let pool = configured_pool(
        tx,
        sources,
        &ctx,
        &[],
        PoolOptions {
            spelling: false,
            multiple: true,
            prepare: false,
            strict_private: true,
        },
        None,
        None,
    )
    .await?;
    let mut result = ReviewScan {
        entry_count: sources.len(),
        unit_count: pool.candidates.len() + pool.choice_failures.len(),
        eligible_count: pool.candidates.len(),
        ..Default::default()
    };
    result.work_seconds = sqlx::query_scalar(
        "SELECT COALESCE(sum(least(coalesce((command->>'work_seconds')::bigint,0),86400)::integer),0)
        FROM private_practice.multiselect_commands WHERE run_id=$1",
    )
    .bind(batch)
    .fetch_one(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    let mut ready = HashSet::new();
    for unit in &pool.candidates {
        for snap in unit
            .answer
            .multi_select
            .iter()
            .chain(&unit.answer.multi_select_variants)
        {
            if ready.insert((unit.publication_id, snap.structure_id)) {
                if snap.evidence.as_ref().is_some_and(|e| e.reviewed.is_some()) {
                    result.reviewed_count += 1
                } else {
                    result.automatic_count += 1
                }
            }
        }
    }
    let existing: Vec<(Uuid, Uuid, String, Option<String>)> = sqlx::query_as(
        "SELECT publication_id,structure_id,state,blocked FROM private_practice.multiselect_reviews
         WHERE run_id=$1 ORDER BY created_at DESC,id DESC",
    )
    .bind(batch)
    .fetch_all(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    let markers = feedback(tx).await?;
    let materials = load_materials(sources, &ctx);
    let mut catalog = Catalogue::load(tx, &materials, &[], &ctx, true).await?;
    let mut seen = HashSet::new();
    for unit in build_with_policy(sources, &ctx, false, true)?.candidates {
        let Some(reason) = pool.choice_failures.get(&unit.unit_key).map(String::as_str) else {
            continue;
        };
        if !matches!(reason, "evidence_incomplete" | "insufficient_distractors") {
            count(&mut result.gaps, reason);
            continue;
        }
        let Some(key) = unit
            .entry_id
            .zip(unit.pos_id)
            .zip(unit.sense_id)
            .map(|((e, p), s)| (e, p, s))
        else {
            continue;
        };
        let Some(m) = materials.get(&key) else {
            continue;
        };
        for structure_id in m.clues.iter().filter_map(|c| c.structure) {
            let Some(f) = frame(m, structure_id, Dialect::Us) else {
                continue;
            };
            let rows = positives(&catalog, m, &f, "B1");
            if rows.len() != 2
                || m.pos.pos != "noun"
                || !seen.insert((m.publication, structure_id, f.form))
                || ready.contains(&(Some(m.publication), structure_id))
            {
                continue;
            }
            let versions: Vec<_> = existing
                .iter()
                .filter(|r| r.0 == m.publication && r.1 == structure_id)
                .collect();
            if versions.iter().any(|r| r.3.as_deref() == Some("structure")) {
                count(&mut result.gaps, "withdrawn");
                continue;
            }
            if versions
                .iter()
                .any(|r| matches!(r.2.as_str(), "draft" | "submitted" | "approved"))
                || versions.first().is_some_and(|r| r.2 == "returned")
            {
                result.existing_count += 1;
                continue;
            }
            catalog.prepare_evidence(tx, &rows, true).await?;
            catalog.contrast.prepare(tx, &rows).await?;
            let selection = Selection {
                target_entry_id: m.entry,
                structure_id,
                distractor_definition_ids: vec![],
            };
            if let Err(issue) = verify(&catalog, m, &f, &selection, &rows, &[]) {
                count(&mut result.gaps, issue);
                continue;
            }
            let task = ReviewTask {
                target: ReviewTarget {
                    target_entry_id: m.entry,
                    structure_id,
                },
                prompt: f.text.into(),
                definitions: rows.iter().map(|r| r.definition.clone()).collect(),
            };
            if markers
                .iter()
                .any(|r| r.kind == "defer" && r.matches(&rows[0].source, structure_id))
            {
                result.deferred.push(task);
            } else {
                result.tasks.push(task);
            }
        }
    }
    stable(tx, &catalog).await?;
    Ok(result)
}

async fn stable(tx: &mut Tx<'_>, catalog: &Catalogue) -> Result<(), AppError> {
    let active: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM private_practice.grants
          WHERE run_id=current_setting('tsz.practice_run',true) AND expires_at>clock_timestamp()
          AND private_practice.readable(student_id,ARRAY[wordlist_id]))",
    )
    .fetch_one(&mut **tx)
    .await
    .map_err(AppError::internal)?;
    if !active {
        return Err(AppError::not_found("当前批次已失效"));
    }
    if review::evidence_revision(tx, catalog.contrast.revision()).await?
        != catalog.evidence_revision
    {
        return Err(conflict("词典已变化，请重新扫描"));
    }
    Ok(())
}

// These are activity cues from the selected definitions, not headword
// mappings or disjointness claims. Missing cues leave the topic for review.
const SCENES: &[(&str, &[&str])] = &[
    (
        "书写与纸面操作",
        &[
            "drawing",
            "writing",
            "sheets of paper",
            "memoranda",
            "recording notes",
            "画线",
            "画画",
            "记笔记",
            "书写",
            "纸张",
            "直线",
        ],
    ),
    (
        "收纳与携带",
        &[
            "container",
            "carry",
            "holding",
            "storage",
            "携带",
            "存放",
            "收纳",
            "容器",
        ],
    ),
    (
        "饮食与烹饪",
        &["food", "meal", "cooking", "drink", "食物", "烹饪", "饮料"],
    ),
    (
        "衣着与防护",
        &[
            "wear",
            "worn",
            "protective",
            "clothing",
            "穿戴",
            "防护",
            "衣服",
        ],
    ),
    (
        "交通出行",
        &[
            "vehicle",
            "travel",
            "transport",
            "passenger",
            "交通",
            "乘客",
            "车辆",
        ],
    ),
    (
        "体育运动",
        &[
            "sport",
            "player",
            "athlete",
            "competition",
            "运动员",
            "球员",
            "比赛",
        ],
    ),
];

fn activity_cues(text: &str) -> BTreeMap<&'static str, &'static str> {
    let tokens = text
        .split(|c: char| !c.is_ascii_alphabetic())
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>();
    let english = format!(" {} ", tokens.join(" "));
    SCENES
        .iter()
        .filter_map(|(name, terms)| {
            terms
                .iter()
                .find(|&&term| {
                    if term.is_ascii() {
                        english.contains(&format!(" {term} "))
                    } else {
                        text.contains(term)
                    }
                })
                .map(|term| (*name, *term))
        })
        .collect()
}

fn cues(option: &ReviewOption) -> BTreeMap<&'static str, &'static str> {
    activity_cues(&format!("{} {}", option.definition, option.glosses.join(" ")).to_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_material_alone_does_not_establish_the_activity() {
        for description in [
            "a case for paper money",
            "a paper or cardboard wrapper",
            "handwritten bank notes",
        ] {
            assert!(!activity_cues(description).contains_key("书写与纸面操作"));
        }
        assert!(activity_cues("binding sheets of paper").contains_key("书写与纸面操作"));
    }
}

struct Ranked {
    row: QuestionCandidate,
    strength: u16,
    signal: Option<String>,
    distance: usize,
    uses: usize,
    supplemental: bool,
}

fn rank_candidate(
    catalog: &Catalogue,
    correct: &[QuestionCandidate],
    sheet: &Sheet,
    row: &QuestionCandidate,
    uses: usize,
) -> Ranked {
    let candidate = &sheet.distractors[0];
    let scenes = cues(candidate);
    let mut best = 0;
    let mut signal = None;
    for (positive, source) in correct.iter().zip(&sheet.correct) {
        let left = &catalog.positive_semantics.contexts[&positive.candidate_ref];
        let right = &catalog.distractor_semantics.contexts[&row.candidate_ref];
        let dictionary = left.as_ref().zip(right.as_ref()).map_or(0, |(a, b)| {
            a.quality(positive, b, row).unwrap_or(0) + a.topic_quality(b)
        });
        let formal = catalog
            .contrast
            .readings(positive)
            .into_iter()
            .find(|a| Some(&a.id) == source.synset.as_ref())
            .zip(
                catalog
                    .contrast
                    .readings(row)
                    .into_iter()
                    .find(|a| Some(&a.id) == candidate.synset.as_ref()),
            )
            .map_or(0, |(a, b)| a.topic_quality(&b));
        let activity = cues(source).into_iter().find_map(|(name, term)| {
            scenes
                .get(name)
                .map(|other| format!("{name}（{term} / {other}）"))
        });
        let score = dictionary + formal + if activity.is_some() { 15 } else { 0 };
        if score > best {
            best = score;
            signal = Some(format!(
                "{} ↔ {} · {}",
                positive.spelling,
                row.spelling,
                activity.as_deref().unwrap_or("词典关联")
            ));
        }
    }
    let distance = correct
        .iter()
        .map(|r| {
            rank(&r.level)
                .unwrap_or_default()
                .abs_diff(rank(&row.level).unwrap_or_default())
        })
        .min()
        .unwrap_or_default();
    Ranked {
        row: row.clone(),
        strength: best,
        signal,
        distance,
        uses,
        supplemental: false,
    }
}

const SHORTLIST: usize = 12;

fn shortlist(mut ranked: Vec<Ranked>, keep: Option<Uuid>) -> Vec<Ranked> {
    ranked.sort_by_key(|r| {
        (
            Some(r.row.source.definition_id) != keep,
            Reverse(r.strength),
            r.distance,
            r.uses,
            r.row.spelling.clone(),
            r.row.candidate_ref.clone(),
        )
    });
    let mut distinct = HashSet::new();
    let mut ordered = Vec::new();
    let mut rest = Vec::new();
    for row in ranked {
        if ordered.len() < SHORTLIST && distinct.insert(row.row.source.entry_id) {
            ordered.push(row)
        } else {
            rest.push(row)
        }
    }
    // Keep an explicit boundary when several readings share one entry.
    for row in &mut rest {
        row.supplemental = true;
    }
    ordered.extend(rest.into_iter().take(SHORTLIST));
    ordered
}

fn build_pairs(rows: &[Ranked], keep: Option<Uuid>) -> Vec<(usize, usize)> {
    let mut pairs = Vec::new();
    for (i, a) in rows.iter().enumerate() {
        if keep.is_some_and(|id| id != a.row.source.definition_id) {
            continue;
        }
        for (j, b) in rows.iter().enumerate().skip(i + 1) {
            if a.row.source.entry_id != b.row.source.entry_id {
                pairs.push((i, j));
            }
        }
    }
    pairs
}

fn take_best_pair(
    pairs: &mut Vec<(usize, usize)>,
    rows: &[Ranked],
    used: &HashSet<Uuid>,
) -> Option<(usize, usize)> {
    // Recompute reuse after accepting each pair, so ties introduce fresh options.
    let (best, _) = pairs.iter().enumerate().min_by_key(|&(_, &(i, j))| {
        let (a, b) = (&rows[i], &rows[j]);
        let reuse = [a, b]
            .iter()
            .filter(|r| used.contains(&r.row.source.sense_id))
            .count();
        (
            b.supplemental,
            Reverse(a.strength.min(b.strength)),
            Reverse(a.strength + b.strength),
            reuse,
            a.distance + b.distance,
            a.uses + b.uses,
            i,
            j,
        )
    })?;
    Some(pairs.swap_remove(best))
}

pub(crate) struct Replacement<'a> {
    pub selection: &'a Selection,
    pub hash: &'a str,
    pub keep: Uuid,
    pub excluded: &'a [Uuid],
}

#[derive(Default, Serialize, Deserialize, ToSchema)]
pub(crate) struct Recommendations {
    pub suggestions: Vec<SuggestedQuestion>,
    pub rejections: BTreeMap<String, usize>,
}

pub(crate) async fn recommend(
    tx: &mut Tx<'_>,
    sources: &[LearningSource],
    target: &ReviewTarget,
    swap: Option<Replacement<'_>>,
) -> Result<Recommendations, AppError> {
    let ctx = context();
    let materials = load_materials(sources, &ctx);
    let mut catalog = Catalogue::load(tx, &materials, &[], &ctx, true).await?;
    let policy = Policy::load(tx).await?;
    let m = materials
        .values()
        .find(|m| {
            m.entry == target.target_entry_id
                && m.clues
                    .iter()
                    .any(|c| c.structure == Some(target.structure_id))
        })
        .ok_or_else(|| invalid("目标不在当前授权词表"))?;
    let f = frame(m, target.structure_id, Dialect::Us).ok_or_else(|| invalid("目标结构不适用"))?;
    let mut correct = positives(&catalog, m, &f, "B1");
    correct.sort_by_key(|r| r.source.definition_id);
    if correct.len() != 2 || m.pos.pos != "noun" {
        return Err(invalid("该结构需要两个独立的名词义项"));
    }
    catalog.prepare_evidence(tx, &correct, true).await?;
    catalog.contrast.prepare(tx, &correct).await?;
    let mut selection = Selection {
        target_entry_id: m.entry,
        structure_id: f.id,
        distractor_definition_ids: vec![],
    };
    verify(&catalog, m, &f, &selection, &correct, &[]).map_err(invalid)?;
    let mut excluded = HashSet::new();
    let mut keep = None;
    let mut keep_second = false;
    if let Some(change) = swap {
        let prior = build_sheet(tx, &mut catalog, m, &materials, change.selection)
            .await?
            .map_err(invalid)?;
        if prior.hash()? != change.hash {
            return Err(conflict("题源已变化，请重新检查"));
        }
        if !change
            .selection
            .distractor_definition_ids
            .contains(&change.keep)
            || change.excluded.len() > 100
        {
            return Err(invalid("保留项必须属于当前题目"));
        }
        keep = Some(change.keep);
        keep_second = change.selection.distractor_definition_ids[1] == change.keep;
        excluded.extend(change.excluded.iter().copied());
        excluded.extend(change.selection.distractor_definition_ids.iter().copied());
        excluded.remove(&change.keep);
    }
    let mut result = Recommendations::default();
    let mut rows = vec![];
    let mut frequency = HashMap::new();
    for release in &policy.releases {
        for option in &release.material.distractors {
            *frequency.entry(option.source.sense_id).or_default() += 1usize;
        }
    }
    let mut multiplicity = HashMap::<Uuid, usize>::new();
    for row in &catalog.rows {
        *multiplicity.entry(row.source.definition_id).or_default() += 1;
    }
    for row in &catalog.rows {
        let s = &row.source;
        if s.entry_id == m.entry || excluded.contains(&s.definition_id) {
            continue;
        }
        let Some(other) = materials.get(&(s.entry_id, s.pos_id, s.sense_id)) else {
            continue;
        };
        if row.part_of_speech != "noun"
            || !within_level(&row.level, "B1")
            || !within_level(&other.sense.level, "B1")
            || other.publication != s.publication_id
            || multiplicity[&s.definition_id] != 1
        {
            count(&mut result.rejections, "ineligible");
            continue;
        }
        if policy
            .feedback
            .iter()
            .any(|r| r.matches(&correct[0].source, f.id) && r.candidate(s))
        {
            count(&mut result.rejections, "feedback");
            continue;
        }
        rows.push(row.clone());
    }
    catalog.prepare_evidence(tx, &rows, false).await?;
    catalog.contrast.prepare(tx, &rows).await?;
    let mut ranked = vec![];
    for row in &rows {
        match verify(
            &catalog,
            m,
            &f,
            &selection,
            &correct,
            std::slice::from_ref(row),
        ) {
            Err(reason) => count(&mut result.rejections, reason),
            Ok(sheet) => ranked.push(rank_candidate(
                &catalog,
                &correct,
                &sheet,
                row,
                frequency
                    .get(&row.source.sense_id)
                    .copied()
                    .unwrap_or_default(),
            )),
        }
    }
    if let Some(id) = keep
        && !ranked.iter().any(|r| r.row.source.definition_id == id)
    {
        count(&mut result.rejections, "feedback");
        return Ok(result);
    }
    let ordered = shortlist(ranked, keep);
    let mut pairs = build_pairs(&ordered, keep);
    let mut used = HashSet::new();
    while let Some((i, j)) = take_best_pair(&mut pairs, &ordered, &used) {
        let (a, b) = if keep_second {
            (&ordered[j], &ordered[i])
        } else {
            (&ordered[i], &ordered[j])
        };
        let pair = [&a.row, &b.row];
        if !result.suggestions.is_empty() && (a.strength == 0 || b.strength == 0) {
            continue;
        }
        selection.distractor_definition_ids = pair.iter().map(|r| r.source.definition_id).collect();
        let wrong = [a.row.clone(), b.row.clone()];
        let mut sheet = match verify(&catalog, m, &f, &selection, &correct, &wrong) {
            Ok(sheet) => sheet,
            Err(reason) => {
                count(&mut result.rejections, reason);
                continue;
            }
        };
        if !attach_sources(tx, &mut sheet).await? {
            count(&mut result.rejections, "source_missing");
            continue;
        }
        let material_hash = sheet.hash()?;
        let candidate = sheet.snapshot(Stamp {
            id: Uuid::nil(),
            hash: String::new(),
        });
        if !candidate.valid() || !policy.allows(&candidate, false) {
            count(&mut result.rejections, "withdrawn");
            continue;
        }
        let signals: Vec<_> = [a.signal.clone(), b.signal.clone()]
            .into_iter()
            .flatten()
            .collect();
        let coverage = format!(
            "“{}”对应两个名词读法：“{}”和“{}”。",
            f.text,
            correct[0].definition.trim_end_matches(['。', '！', '？']),
            correct[1].definition.trim_end_matches(['。', '！', '？'])
        );
        let topic = (signals.len() == 2).then(|| signals.join("；"));
        result.suggestions.push(SuggestedQuestion {
            material: sheet,
            material_hash,
            coverage,
            topic,
            signals,
        });
        used.extend(pair.iter().map(|r| r.source.sense_id));
        if result.suggestions.len() == 3 {
            break;
        }
    }
    stable(tx, &catalog).await?;
    Ok(result)
}

pub(crate) fn frame_identity(
    sources: &[LearningSource],
    target: &ReviewTarget,
) -> Result<(Uuid, Uuid), AppError> {
    let materials = load_materials(sources, &context());
    materials
        .values()
        .filter(|m| {
            m.entry == target.target_entry_id
                && m.clues
                    .iter()
                    .any(|c| c.structure == Some(target.structure_id))
        })
        .find_map(|m| frame(m, target.structure_id, Dialect::Us).map(|f| (m.publication, f.form)))
        .ok_or_else(|| invalid("目标结构不属于本批"))
}
