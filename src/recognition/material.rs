//! Derived data only. The original lexicon and the student's dialect projection remain authoritative.
use super::{dto::*, *};
use crate::{
    cefr,
    learning_tasks::question,
    lexicon::{
        dto::{Dialect, PronunciationStyle},
        published::{CurrentPublication, PublishedContentV3, allowed_form_senses},
    },
    lexicon_next::publication_model::NextPublicationSnapshot,
};
use sqlx::types::Json as DbJson;
use std::collections::{BTreeSet, HashMap};
use std::sync::LazyLock;

pub(super) type Term = RecognitionSource;
pub(super) type Proposal = RecognitionDraft;
pub(super) type Peer = RecognitionPeer;
static FRAMES: LazyLock<Vec<Frame>> = LazyLock::new(|| {
    include_str!("../../ops/choice_quality/frames.tsv")
        .lines()
        .chain(include_str!("../../ops/choice_quality/parallel_frames.tsv").lines())
        .filter(|s| !s.starts_with('#') && !s.is_empty())
        .map(|line| {
            let mut cells = line.split('\t');
            Frame {
                name: cells.next().unwrap(),
                pos: cells.next().unwrap(),
                format: cells.next().unwrap(),
                words: cells
                    .next()
                    .unwrap()
                    .split_whitespace()
                    .map(|token| token.split_once('=').unwrap())
                    .collect(),
            }
        })
        .collect()
});

struct Frame {
    name: &'static str,
    pos: &'static str,
    format: &'static str,
    words: HashMap<&'static str, &'static str>,
}
impl Frame {
    fn matches(&self, t: &Term) -> bool {
        self.pos == t.pos
            && [&t.word, &t.british_word].iter().any(|word| {
                self.words
                    .get(word.to_lowercase().as_str())
                    .is_some_and(|label| {
                        parts(label).any(|v| parts(&t.default_label).any(|p| p == v))
                    })
            })
    }
    fn sentence(&self, w: &str) -> String {
        let s = self.format.replace("{word}", w);
        if self.format.starts_with("{word}") {
            let mut chars = s.chars();
            if let Some(first) = chars.next() {
                return first.to_uppercase().collect::<String>() + chars.as_str();
            }
        }
        s
    }
}
pub(super) fn categories() -> Vec<String> {
    let mut all: BTreeSet<_> = FRAMES.iter().map(|v| v.name.to_owned()).collect();
    all.extend("人物身份 亲属关系 服务场所 教学场所 职业 设备工具 食品饮料 动物 植物 医学健康 自然地理 天气 身体部位 居家物品 交通方式 衣着饰品 科技网络 物质材料 金融 法律 行为过程 情绪态度 社会关系 事件 文化艺术 学科领域 书面信息 抽象概念 数量单位 频率 时间顺序 感知动作 人际交流 身体动作 物体操作 位置移动 状态变化 认知 情态动词 颜色形状 大小程度 性格 特性 判断评价 比较级 时间介词 空间介词 关系介词 数量限定 指代 连词 感叹词".split_whitespace().map(str::to_owned));
    all.into_iter().collect()
}
pub(super) fn parts(label: &str) -> impl Iterator<Item = &str> {
    label
        .split(['；', '，', '、', ';', '/', ',', '。'])
        .map(|s| s.trim().trim_end_matches('的'))
        .filter(|s| !s.is_empty())
}
pub(super) fn overlap(a: &str, b: &str) -> bool {
    let numeral = |v: &str| {
        v.chars()
            .all(|c| "零一二三四五六七八九十百千万亿两".contains(c))
    };
    parts(a).any(|x| {
        parts(b)
            .any(|y| x == y || (!(numeral(x) && numeral(y)) && (x.contains(y) || y.contains(x))))
    })
}
fn stable_rank(word: &str, value: &str) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    Sha256::digest(format!("{word}:{value}")).into()
}
static UNSAFE: LazyLock<Vec<Vec<&str>>> = LazyLock::new(|| {
    include_str!("../../ops/choice_quality/unsafe_groups.txt")
        .lines()
        .map(|line| line.split_whitespace().collect())
        .collect()
});
// Direct hypernym edges, separate from mutually exclusive synonym sets.
static PARENTS: LazyLock<HashMap<&str, Vec<&str>>> = LazyLock::new(|| {
    include_str!("../../ops/choice_quality/containment.tsv")
        .lines()
        .filter(|s| !s.starts_with('#') && !s.is_empty())
        .map(|line| {
            let (key, members) = line
                .split_once('\t')
                .expect("tab-separated parent and children");
            (key, members.split_whitespace().collect())
        })
        .collect()
});
fn incompatible(word: &str, a: &str, b: &str) -> bool {
    let contains = |a: &str, b: &str| {
        parts(a).any(|x| {
            parts(b).any(|y| {
                curriculum::subtype(x, y) || PARENTS.get(x).is_some_and(|set| set.contains(&y))
            })
        })
    };
    if overlap(a, b) || contains(a, b) || contains(b, a) {
        return true;
    }
    let in_group = |s: &str, group: &[&str]| parts(s).any(|v| group.contains(&v));
    if UNSAFE
        .iter()
        .any(|group| in_group(a, group) && in_group(b, group))
    {
        return true;
    }
    let (left, right): (&[&str], &[&str]) = match word.to_ascii_lowercase().as_str() {
        "pack" => (&["包", "一包"], &["一套", "一组", "一副"]),
        "silly" => (&["愚蠢", "傻"], &["不必要", "荒唐"]),
        "uncomfortable" => (&["身体不舒服", "不舒服"], &["紧张", "不自在"]),
        _ => return false,
    };
    (in_group(a, left) && in_group(b, right)) || (in_group(b, left) && in_group(a, right))
}
fn usage_conflict(word: &str, pos: &str, s: &str, d: &Proposal) -> bool {
    let has = |words: &[&str]| {
        std::iter::once(d.short_definition.as_str())
            .chain(d.distractors.iter().map(|p| p.definition.as_str()))
            .any(|label| parts(label).any(|x| words.contains(&x)))
    };
    static FAMILY: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"\bvisit(?:s|ed|ing)? (?:my|his|her|their|our|your) family\b").unwrap()
    });
    static YESTERDAY: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r"\b(?:called|visited|arrived|left|came|met|went)(?: me| us| her| him)? yesterday\b",
        )
        .unwrap()
    });
    static FIGHTING: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"\bthe fighting (?:between|in|over|was|has|had|lasted)\b").unwrap()
    });
    match (word.to_ascii_lowercase().as_str(), pos) {
        ("speaker", "noun") => {
            has(&["演讲者", "发言者", "发言人", "扬声器"])
                && (s.contains("speaker of ") || s.contains("fluent speaker"))
        }
        ("fighting", "adjective") => FIGHTING.is_match(s),
        ("family", "noun") => has(&["家庭"]) && FAMILY.is_match(s),
        ("yesterday", "noun") => YESTERDAY.is_match(s),
        _ => false,
    }
}
pub(super) fn short(label: &str) -> bool {
    !label.is_empty()
        && !label.starts_with(['；', '、'])
        && !label.ends_with(['；', '、'])
        && label.matches(['；', '、']).count() <= 1
        && label.chars().any(|c| matches!(c, '\u{3400}'..='\u{9fff}'))
        && label.chars().count() <= 12
        && label.trim() == label
        && label
            .chars()
            .all(|c| matches!(c, '\u{3400}'..='\u{9fff}' | '…' | '；' | '、'))
        && (1..=2).contains(&parts(label).count())
}
#[derive(serde::Serialize)]
pub(super) struct IndexedSource {
    #[serde(flatten)]
    source: Term,
    ipa_us: Option<String>,
    ipa_gb: Option<String>,
}

fn forms(doc: &PublishedContentV3, region: Dialect) -> HashMap<Uuid, (String, Option<String>)> {
    let mut result = HashMap::new();
    for pos in &doc.forms.pos {
        for f in &pos.forms {
            if f.form_type.as_str() != "base" || doc.excluded_form_ids.contains(&f.id) {
                continue;
            }
            if let Some(v) = f
                .regional_variants
                .variants()
                .into_iter()
                .find(|v| v.dialect == region || v.dialect == Dialect::Common)
            {
                for s in allowed_form_senses(pos, &doc.meanings, f.id) {
                    result.entry(s.id).or_insert_with(|| {
                        let ipa = v
                            .pronunciations
                            .iter()
                            .filter(|p| {
                                matches!(
                                    p.style,
                                    Some(PronunciationStyle::Citation | PronunciationStyle::Normal)
                                )
                            })
                            .filter(|p| !p.dict_phonetic.trim().is_empty())
                            .min_by_key(|p| p.style != Some(PronunciationStyle::Citation))
                            .map(|p| p.dict_phonetic.trim().to_owned());
                        (v.spelling.trim().to_string(), ipa)
                    });
                }
            }
        }
    }
    result
}
pub(super) fn project(
    entry: Uuid,
    publication: Uuid,
    student: Value,
    mut snapshot: Value,
) -> Result<Vec<IndexedSource>, AppError> {
    let content = CurrentPublication {
        entry_id: entry,
        publication_id: publication,
        snapshot: student,
        archive_generation: 0,
        is_next: true,
        teaching_eligible: true,
    };
    let us = forms(&content.question_content(Some("AmE"))?, Dialect::Us);
    let gb = forms(&content.question_content(Some("BrE"))?, Dialect::Uk);
    if let Some(draft) = snapshot.get_mut("draft") {
        crate::lexicon_next::model::strip_legacy_creation_detection(draft);
    }
    let doc: NextPublicationSnapshot =
        serde_json::from_value(snapshot).map_err(AppError::internal)?;
    let mut terms_out = vec![];
    let senses = &doc.draft.senses;
    for s in senses {
        let (Some(pos), Some(level)) = (&s.part_of_speech, &s.level) else {
            continue;
        };
        if cefr::rank(level).is_none() {
            continue;
        }
        let accessible = |l: Option<&str>| l.is_some_and(|l| cefr::within_level(l, level));
        let raw: Vec<_> = s
            .definitions
            .iter()
            .filter(|d| {
                d.locale == "zh-Hans"
                    && accessible(d.level.as_deref())
                    && matches!(
                        d.style,
                        crate::lexicon_next::model::NextDefinitionStyle::Definition
                    )
            })
            .collect();
        let definitions: Vec<_> = raw.iter().map(|d| d.text.clone()).collect();
        let equivalents: Vec<_> = s
            .equivalents
            .iter()
            .filter(|d| d.locale == "zh-Hans")
            .map(|d| d.text.clone())
            .collect();
        let english = s
            .definitions
            .iter()
            .filter(|d| d.locale.starts_with("en"))
            .map(|d| d.text.clone())
            .collect();
        let other_meanings = senses
            .iter()
            .filter(|v| v.id != s.id)
            .flat_map(|v| {
                v.definitions
                    .iter()
                    .filter(|d| d.locale == "zh-Hans")
                    .map(|d| d.text.clone())
                    .chain(
                        v.equivalents
                            .iter()
                            .filter(|d| d.locale == "zh-Hans")
                            .map(|d| d.text.clone()),
                    )
            })
            .collect();
        let conflicts = s
            .relations
            .iter()
            .flatten()
            .filter(|r| r.relation != "antonym")
            .filter_map(|r| {
                r.target_word_id
                    .map(|v| v.to_string())
                    .or_else(|| r.pending_target_headword.clone())
            })
            .collect();
        let examples = doc
            .sentence_resources
            .iter()
            .filter(|t| {
                s.sentence_ids
                    .as_ref()
                    .is_some_and(|ids| ids.contains(&t.id))
            })
            .flat_map(|t| {
                t.draft.variants.iter().map(|v| RecognitionExample {
                    sentence_id: t.id,
                    variant_id: v.id,
                    locale: v.locale.clone(),
                    level: v.level.clone(),
                    text: v.content.text().to_string(),
                })
            })
            .collect();
        // Never silently crop dictionary explanations. A single short equivalent may be suggested
        // if it is already attested within an eligible definition of the same meaning.
        let label = equivalents
            .iter()
            .filter(|x| {
                short(x)
                    && definitions.iter().any(|d| {
                        parts(d).any(|p| p == x.trim_end_matches('的'))
                            || pos == "numeral" && d.contains(*x)
                    })
            })
            .min_by_key(|x| x.len())
            .or_else(|| {
                definitions
                    .iter()
                    .filter(|x| short(x))
                    .min_by_key(|x| x.len())
            })
            .cloned()
            .unwrap_or_default();
        let mut term = Term {
            id: Uuid::now_v7(),
            entry_id: entry,
            publication_id: publication,
            meaning_id: s.id,
            entry_level: senses
                .iter()
                .filter_map(|x| x.level.as_deref().and_then(cefr::rank))
                .min()
                .map(|rank| cefr::LEVELS[rank].to_string())
                .unwrap_or_else(|| level.clone()),
            level: level.clone(),
            pos: pos.clone(),
            word: us.get(&s.id).map(|v| v.0.clone()).unwrap_or_default(),
            british_word: gb.get(&s.id).map(|v| v.0.clone()).unwrap_or_default(),
            definitions,
            english,
            equivalents,
            other_meanings,
            conflicts,
            examples,
            context_only: s.depends_on_context.unwrap_or(false)
                || raw.iter().all(|d| d.grammar_structure_id.is_some()),
            default_label: label,
            category: String::new(),
        };
        if let Some(f) = FRAMES.iter().find(|f| f.matches(&term)) {
            term.category = f.name.into()
        }
        terms_out.push(IndexedSource {
            source: term,
            ipa_us: us.get(&s.id).and_then(|v| v.1.clone()),
            ipa_gb: gb.get(&s.id).and_then(|v| v.1.clone()),
        });
    }
    Ok(terms_out)
}

impl Term {
    pub(super) fn peer(&self) -> Peer {
        Peer {
            id: self.id,
            entry_id: self.entry_id,
            word: self.word.clone(),
            british_word: self.british_word.clone(),
            level: self.level.clone(),
            definition: self.default_label.clone(),
        }
    }
    fn excludes(&self, other: &Term, label: &str) -> bool {
        let values = [&other.word, &other.british_word];
        self.entry_id == other.entry_id
            || values.iter().any(|word| {
                word.eq_ignore_ascii_case(&self.word)
                    || word.eq_ignore_ascii_case(&self.british_word)
            })
            || incompatible(&self.word, &self.default_label, label)
            || curriculum::mixed(&self.pos, &self.default_label, label)
            || self
                .conflicts
                .iter()
                .any(|id| id == &other.entry_id.to_string() || id.eq_ignore_ascii_case(&other.word))
            || self
                .other_meanings
                .iter()
                .chain(&self.equivalents)
                .chain(&self.definitions)
                .any(|text| {
                    // A direction marker inside a compound explanation does not
                    // license the bare preposition. Preserve literal aliases and
                    // all direct option-to-option exclusions above.
                    if self.pos == "preposition"
                        && other.pos == "preposition"
                        && matches!(label, "从" | "到")
                    {
                        return parts(text).any(|part| match (self.word.as_str(), part) {
                            ("through", "从头到尾") | ("into", "到……里") => false,
                            _ => overlap(part, label),
                        });
                    }
                    overlap(text, label)
                })
    }
    pub(super) fn options_allowed(&self, other: &Term) -> bool {
        !other.context_only
            && !curriculum::wrong_role(self, other)
            && !other.word.is_empty()
            && !other.british_word.is_empty()
            && self.pos == other.pos
            && short(&other.default_label)
            && (cefr::within_level(&other.level, &self.level)
                || curriculum::simple_peer(self, other))
            && self.distinct(other)
    }
    pub(super) fn distinct(&self, other: &Term) -> bool {
        !self.excludes(other, &other.default_label) && !other.excludes(self, &self.default_label)
    }
}
/// Use a single attested reading from this exact sense. A grammar-dependent
/// translation is a temporary option for AI checking only, never independent.
pub(super) fn contextual_label(t: &Term) -> Option<String> {
    if t.word.is_empty() || t.british_word.is_empty() || t.definitions.is_empty() {
        return None;
    }
    let mut labels = t
        .equivalents
        .iter()
        .filter(|s| short(s) && !s.contains('；'))
        .chain(t.definitions.iter().filter(|s| short(s)))
        .collect::<Vec<_>>();
    labels.sort_by_key(|s| (s.contains('；'), s.chars().count()));
    labels
        .into_iter()
        .find(|s| {
            let mut candidate = t.clone();
            candidate.default_label.clone_from(s);
            !t.context_only || FRAMES.iter().any(|f| f.matches(&candidate))
        })
        .cloned()
}

// Broader than the exact token used for insertion. Count possessives and
// hyphenated derivatives too, even when a spelling occurs repeatedly.
fn mentions(text: &str, word: &str) -> usize {
    if word.is_empty() {
        return 0;
    }
    let lower = text.to_ascii_lowercase();
    let form = word.to_ascii_lowercase();
    lower
        .match_indices(&form)
        .filter(|(i, _)| {
            !text[..*i]
                .chars()
                .next_back()
                .is_some_and(char::is_alphabetic)
                && !text[*i + form.len()..]
                    .chars()
                    .next()
                    .is_some_and(char::is_alphabetic)
        })
        .count()
}
pub(super) fn locate(text: &str, word: &str) -> bool {
    if word.is_empty()
        || text.trim() != text
        || text.chars().count() > 160
        || !(3..=18).contains(&text.split_whitespace().count())
        || !question::english_spelling(text)
        || text.contains(['[', ']', '<', '>', '+', '_'])
    {
        return false;
    }
    text.split(|c: char| !c.is_alphabetic() && !matches!(c, '-' | '\'' | '’'))
        .filter(|t| t.eq_ignore_ascii_case(word))
        .count()
        == 1
}
pub(super) fn plan(t: &Term, pool: &[Term]) -> Proposal {
    let mut d = Proposal {
        short_definition: t.default_label.clone(),
        category: t.category.clone(),
        ..Default::default()
    };
    let mut best = 0;
    // Among equally suitable frames vary the context without relying on import order.
    let mut frames = FRAMES.iter().filter(|f| f.matches(t)).collect::<Vec<_>>();
    frames.sort_by_cached_key(|f| stable_rank(&t.word, f.name));
    for f in frames {
        let mut group: Vec<&Term> = vec![];
        for v in pool.iter().filter(|p| f.matches(p)) {
            if group.iter().all(|m| m.distinct(v)) {
                group.push(v);
            }
            if group.len() == 3 {
                break;
            }
        }
        if group.len() > best {
            d.category = f.name.into();
            best = group.len();
            d.us_sentence = f.sentence(&t.word);
            d.gb_sentence = f.sentence(&t.british_word);
            d.distractors = group.iter().map(|q| q.peer()).collect();
        }
        if best == 3 {
            break;
        }
    }
    for (slot, locale, word) in [
        (&mut d.us_sentence, "en-US", &t.word),
        (&mut d.gb_sentence, "en-GB", &t.british_word),
    ] {
        if slot.is_empty()
            && let Some(row) = t.examples.iter().find(|s| {
                s.locale == locale
                    && cefr::within_level(&s.level, &t.level)
                    && locate(&s.text, word)
            })
        {
            *slot = row.text.clone();
        }
    }
    d.common_text = !d.us_sentence.is_empty() && d.us_sentence == d.gb_sentence;
    d
}
pub(super) fn diagnose(t: &Term, d: &Proposal, peers: &[Term]) -> Vec<String> {
    let mut problems = BTreeSet::new();
    if !categories().contains(&d.category) {
        problems.insert("请确认语义分类");
    }
    if !short(&d.short_definition) {
        problems.insert("请使用不超过 12 字的中文短义");
    }
    if t.definitions.is_empty() && t.equivalents.is_empty() {
        problems.insert("本级缺少可信中文依据");
    }
    if d.common_text && (d.us_sentence != d.gb_sentence || t.word != t.british_word) {
        problems.insert("共用例句需保证英美拼写、文字一致");
    }
    for (s, w) in [(&d.us_sentence, &t.word), (&d.gb_sentence, &t.british_word)] {
        if !locate(s, w)
            || mentions(s, w) != 1
            || [&t.word, &t.british_word]
                .into_iter()
                .any(|alternate| !alternate.eq_ignore_ascii_case(w) && mentions(s, alternate) > 0)
        {
            problems.insert("英美例句须包含且仅包含一次对应的目标词形");
        }
        let lowercase = s.to_lowercase();
        if t.examples
            .iter()
            .any(|a| a.text == *s && !cefr::within_level(&a.level, &t.level))
        {
            problems.insert("引用的例句超过义项等级");
        }
        if usage_conflict(w, &t.pos, &lowercase, d) {
            problems.insert("句中词性或含义与短义不符");
        }
    }
    if d.distractors.len() != 3 || peers.len() != 3 {
        problems.insert("请选满三个不同的干扰项");
    }
    let mut labels = vec![d.short_definition.as_str()];
    let mut target = t.clone();
    target.default_label.clone_from(&d.short_definition);
    for (i, p) in peers.iter().enumerate() {
        if !target.options_allowed(p) || !t.distinct(p) || peers[..i].iter().any(|q| !q.distinct(p))
        {
            problems.insert("选项来源、词性、等级或词义存在冲突");
        }
        if [&p.word, &p.british_word]
            .into_iter()
            .any(|word| mentions(&d.us_sentence, word) > 0 || mentions(&d.gb_sentence, word) > 0)
        {
            problems.insert("例句包含干扰项词形");
        }
        labels.push(&p.default_label);
    }
    for (i, label) in labels.iter().enumerate() {
        for other in &labels[..i] {
            if curriculum::mixed(&t.pos, label, other) {
                problems.insert("教学选项对照维度不一致");
            }
            if incompatible(&t.word, label, other) {
                problems.insert("选项存在近义或包含关系");
            }
            let a = label.chars().count();
            let b = other.chars().count();
            if a.max(b) > 5.max(a.min(b) * 2 + 1) || a.abs_diff(b) > 5 {
                problems.insert("请调整选项长度，避免显露正解");
            }
        }
    }
    problems.into_iter().map(String::from).collect()
}
// These are proposals, never proofs. Every selected reference still has to
// survive both the exact source check and the independent language checks.
pub(super) fn templates(t: &Term, pool: &[Term]) -> Vec<(&'static str, Vec<usize>)> {
    let mut proposals: Vec<_> = FRAMES
        .iter()
        .filter(|f| f.matches(t))
        .filter_map(|f| {
            let mut members = pool
                .iter()
                .enumerate()
                .filter(|(_, v)| f.matches(v))
                .map(|(n, v)| (n + 1, v))
                .collect::<Vec<_>>();
            members
                .sort_by_cached_key(|(_, v)| (v.level != t.level, stable_rank(&t.word, &v.word)));
            (members.len() >= 3).then(|| {
                (
                    f.format,
                    members
                        .into_iter()
                        .take(3)
                        .map(|(n, _)| n)
                        .collect::<Vec<_>>(),
                )
            })
        })
        .collect();
    proposals.sort_by_cached_key(|(frame, _)| stable_rank(&t.word, frame));
    proposals.truncate(3);
    proposals
}
pub(super) fn frame_words(term: &Term) -> Vec<&'static str> {
    FRAMES
        .iter()
        .filter(|f| f.matches(term))
        .flat_map(|f| f.words.keys().copied())
        .collect()
}

pub(super) async fn alternatives(
    conn: &mut sqlx::PgConnection,
    term: &Term,
    q: &str,
) -> Result<Vec<Term>, AppError> {
    let words = frame_words(term);
    let rows:Vec<DbJson<Term>>=sqlx::query_scalar("SELECT material FROM recognition.peer_sources WHERE pos=$1 AND (level=ANY(public.cefr_levels_through($2)) OR (definition=ANY($9) AND definition=ANY($10))) AND entry_id<>$3 AND ($4='' OR strpos(lower(word),lower($4))>0 OR strpos(definition,$4)>0) ORDER BY (definition=ANY($9)) DESC, (level=ANY(public.cefr_levels_through($2))) DESC, (lower(word)=ANY($5)) DESC, (category=$7 AND category<>'') DESC, (level=$2) DESC,abs(char_length(definition)-$6),md5(word || $8),id LIMIT 240")
        .bind(&term.pos).bind(&term.level).bind(term.entry_id).bind(q).bind(&words).bind(term.default_label.chars().count()as i32).bind(&term.category).bind(&term.word)
        .bind(curriculum::preferred(term)).bind(curriculum::simple_labels())
        .fetch_all(conn).await.map_err(AppError::internal)?;
    Ok(rows
        .into_iter()
        .map(|r| r.0)
        .filter(|p| term.options_allowed(p))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_ambiguities_are_rejected_in_any_option_order() {
        for (word, a, b) in [
            ("pack", "一包", "一套"),
            ("silly", "愚蠢的", "荒唐"),
            ("uncomfortable", "不舒服", "不自在"),
            ("gold", "黄金", "金属"),
            ("museum", "美术馆", "博物馆"),
            ("start", "开始", "起源"),
        ] {
            assert!(incompatible(word, a, b));
            assert!(incompatible(word, b, a));
        }
        assert!(!incompatible("gold", "黄金", "银"));
        assert!(!incompatible("school", "学校", "医院"));
    }

    #[test]
    fn meaning_and_pos_counterexamples_do_not_pass_by_matching_the_word() {
        for (word, pos, gloss, sentence) in [
            (
                "fighting",
                "adjective",
                "战斗的",
                "the fighting lasted all night.",
            ),
            ("family", "noun", "家庭", "we visited our family in july."),
            ("yesterday", "noun", "昨天", "she called me yesterday."),
            (
                "speaker",
                "noun",
                "发言者",
                "he is a fluent speaker of spanish.",
            ),
        ] {
            assert!(locate(sentence, word));
            let draft = Proposal {
                short_definition: gloss.to_string(),
                ..Default::default()
            };
            assert!(usage_conflict(word, pos, sentence, &draft));
        }
        assert!(!usage_conflict(
            "family",
            "noun",
            "this family has three children.",
            &Proposal {
                short_definition: "家庭".into(),
                ..Default::default()
            }
        ));
        assert!(!locate("A cat-like toy.", "cat"));
        assert!(locate("A catalog shows a cat.", "cat"));
        assert!(!locate("The cat sees a cat.", "cat"));
        for invalid in [
            "",
            "…",
            "含义、",
            "含义；；第二义",
            "极长的解释不能直接截断变成可信的短义",
        ] {
            assert!(!short(invalid))
        }
    }
}

#[cfg(test)]
mod relation_tests {
    use super::*;
    #[test]
    fn rejects_parent_child_but_allows_contrasting_siblings() {
        for (parent, child) in [
            ("建筑物", "电影院"),
            ("房间", "厨房"),
            ("乐器", "小提琴"),
            ("职业运动员", "球员"),
            ("食物", "火腿"),
            ("音乐家", "钢琴家"),
            ("交通工具", "火车"),
            ("聪明的", "聪慧的"),
        ] {
            assert!(incompatible("test", parent, child), "{parent}/{child}");
            assert!(incompatible("test", child, parent));
        }
        for (x, y) in [
            ("电影院", "博物馆"),
            ("火车", "出租车"),
            ("钢琴", "小提琴"),
            ("厨房", "书房"),
            ("足球", "棒球"),
            ("八", "十八"),
        ] {
            assert!(!incompatible("test", x, y), "{x}/{y}");
        }
    }
}
#[cfg(test)]
mod curriculum_tests {
    use super::*;
    #[test]
    fn hierarchy_rejects_descendants_aliases_and_overlaps_but_not_siblings() {
        for (a, b) in [
            ("食物", "汤"),
            ("食物", "色拉"),
            ("食品", "沙拉"),
            ("生物", "小狗"),
            ("乐器", "吉他"),
            ("食物", "水果"),
            ("食物", "番茄汤"),
            ("哺乳动物", "狗"),
            ("水果", "草莓"),
        ] {
            assert!(incompatible("test", a, b), "{a} {b}");
            assert!(incompatible("test", b, a));
        }
        for (x, y) in [
            ("汤", "色拉"),
            ("狗", "牛"),
            ("钟", "书桌"),
            ("食物", "食欲"),
            ("西", "东"),
        ] {
            assert!(!incompatible("test", x, y));
        }
    }
}
