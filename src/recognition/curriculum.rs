//! Only the type hierarchy is transitive. Contextual exclusions, part-whole
//! pairs and teaching axes are maintained separately and never imply ancestry.
use super::material::{Term, parts};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

type Labels = BTreeSet<&'static str>;
type Hierarchy = BTreeMap<&'static str, Labels>;
fn closure(source: &'static str) -> Hierarchy {
    let mut edges = Hierarchy::new();
    for line in source
        .lines()
        .filter(|s| !s.starts_with('#') && !s.is_empty())
    {
        let (parent, children) = line.split_once('\t').expect("parent and subtypes");
        edges
            .entry(parent)
            .or_default()
            .extend(children.split_whitespace());
    }
    let mut all = Hierarchy::new();
    for (&root, children) in &edges {
        let mut queue: Vec<_> = children.iter().copied().collect();
        let descendants = all.entry(root).or_default();
        while let Some(node) = queue.pop() {
            assert_ne!(node, root, "classification cycle at {root}");
            if descendants.insert(node)
                && let Some(nodes) = edges.get(node)
            {
                queue.extend(nodes.iter().copied());
            }
        }
    }
    all
}
static TYPES: LazyLock<Hierarchy> =
    LazyLock::new(|| closure(include_str!("../../ops/choice_quality/taxonomy.tsv")));
pub(super) fn subtype(parent: &str, child: &str) -> bool {
    TYPES
        .get(parent)
        .is_some_and(|children| children.contains(child))
}

struct Axis {
    pos: &'static str,
    name: &'static str,
    members: Labels,
}
impl Axis {
    fn matches(&self, label: &str) -> bool {
        parts(label).any(|fragment| self.members.contains(fragment))
    }
}
static AXES: LazyLock<Vec<Axis>> = LazyLock::new(|| {
    include_str!("../../ops/choice_quality/teaching_groups.tsv")
        .lines()
        .filter(|s| !s.starts_with('#') && !s.is_empty())
        .map(|line| {
            let mut words = line.split_whitespace();
            let pos = words.next().expect("part of speech");
            let name = words.next().expect("teaching dimension");
            let members = words.flat_map(parts).collect();
            Axis { pos, name, members }
        })
        .collect()
});
// A homograph matching a Chinese label is not itself evidence of membership.
// Some sources distinguish physical balls from activities but display both as 球.
fn literal_ball(peer: &Term) -> bool {
    peer.definitions
        .iter()
        .any(|d| d.ends_with("球（球）") || d.ends_with("球(球)"))
}
pub(super) fn wrong_role(target: &Term, peer: &Term) -> bool {
    let activity = |term: &Term| {
        !literal_ball(term)
            && axes(&term.pos, &term.default_label)
                .any(|a| matches!(a.name, "运动项目" | "比赛球类"))
    };
    (literal_ball(peer) && activity(target)) || (literal_ball(target) && activity(peer))
}

pub(super) fn affinity(target: &Term, peer: &Term) -> bool {
    axes(&target.pos, &target.default_label)
        .any(|axis| axis.pos == peer.pos && axis.matches(&peer.default_label))
}

fn axes<'a>(pos: &'a str, label: &'a str) -> impl Iterator<Item = &'static Axis> + 'a {
    AXES.iter()
        .filter(move |axis| axis.pos == pos && axis.matches(label))
}
pub(super) fn preferred(term: &Term) -> Vec<String> {
    let mut hints = BTreeSet::new();
    for axis in axes(&term.pos, &term.default_label) {
        for word in &axis.members {
            hints.insert((*word).to_owned());
            if matches!(term.pos.as_str(), "adjective" | "determiner") {
                hints.insert(format!("{word}的"));
            }
        }
    }
    hints.into_iter().collect()
}
// Keep projections local to the numbered pool. A label in the TSV can never
// create a peer, promote an unpublished sense or silently bind a homograph.
pub(super) fn project(term: &Term, pool: &[Term]) -> Value {
    let groups = axes(&term.pos, &term.default_label)
        .filter_map(|axis| {
            let peers: Vec<_> = pool
                .iter()
                .enumerate()
                .filter(|(_, p)| {
                    p.pos == axis.pos && axis.matches(&p.default_label) && !wrong_role(term, p)
                })
                .map(|(i, _)| i + 1)
                .collect();
            (peers.len() >= 2).then(|| json!({"name":axis.name,"peers":peers}))
        })
        .collect::<Vec<_>>();
    json!({"version":1,"groups":groups})
}

// Only Chinese is shown to the learner. Never authorize a target this way.
// Require an exact, reviewed everyday gloss, with one clear published sense.
static SIMPLE: LazyLock<BTreeMap<&'static str, Labels>> = LazyLock::new(|| {
    let mut words: BTreeMap<&'static str, Labels> = BTreeMap::new();
    for line in include_str!("../../ops/choice_quality/simple_chinese.tsv")
        .lines()
        .filter(|line| !line.starts_with('#') && !line.is_empty())
    {
        let (pos, labels) = line.split_once('\t').expect("POS and learner-safe labels");
        words
            .entry(pos)
            .or_default()
            .extend(labels.split_whitespace());
    }
    words
});
pub(super) fn simple_labels() -> Vec<&'static str> {
    SIMPLE
        .values()
        .flat_map(|values| values.iter().copied())
        .collect()
}
pub(super) fn simple_peer(target: &Term, peer: &Term) -> bool {
    let label = peer.default_label.as_str();
    target.level != "Pre-A1"
        && crate::cefr::rank(&target.level).is_some()
        && crate::cefr::rank(&peer.level).is_some()
        && target.pos == peer.pos
        && !peer.context_only
        && !wrong_role(target,peer)
        // A reviewer may edit the displayed short label. Joining an axis via
        // that edit must not authorize a different target sense across grades.
        && target.equivalents.iter().chain(&target.definitions)
            .any(|s| s.trim()==target.default_label || parts(s).any(|v|v==target.default_label.trim_end_matches('的')))
        && SIMPLE
            .get(peer.pos.as_str())
            .is_some_and(|words| words.contains(label))
        && peer
            .equivalents
            .iter()
            .chain(&peer.definitions)
            .any(|s| s.trim() == label)
        && axes(&target.pos, &target.default_label).any(|axis| axis.matches(label))
}

// Cross-axis exclusions are contextual, not dictionary synonym claims.
pub(super) fn mixed(pos: &str, label: &str, other: &str) -> bool {
    let pairs: &[(&[&str], &[&str])] = match pos {
        "adverb" => &[(
            &[
                "总是",
                "经常",
                "从不",
                "通常",
                "偶尔",
                "有时",
                "在某些时候",
                "大多数时候",
                "很少",
            ],
            &[
                "昨天",
                "今天",
                "明天",
                "刚刚",
                "随后",
                "日后",
                "首先",
                "立即",
                "在昨天",
                "今晚",
            ],
        )],
        "noun" => &[(
            &["青少年", "成年人", "老人", "婴儿", "儿童", "小孩"],
            &[
                "学生",
                "初学者",
                "运动员",
                "获胜者",
                "旅行者",
                "爱好者",
                "粉丝",
            ],
        )],
        "adjective" => &[
            (&["在线", "线下"], &["专业", "有限", "在职", "海外", "室内"]),
            (&["海外", "南部", "东部", "外国"], &["室内", "在线", "在职"]),
        ],
        _ => &[],
    };
    pairs.iter().any(|(a, b)| {
        parts(label).any(|x| {
            parts(other)
                .any(|y| a.contains(&x) && b.contains(&y) || b.contains(&x) && a.contains(&y))
        })
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn scope_and_contrast_are_independent_of_classification() {
        assert!(axes("adverb", "通常").any(|a| a.matches("有时") && !a.matches("刚刚")));
        assert!(axes("noun", "名字").any(|a| a.matches("国籍") && a.matches("年龄")));
        assert!(axes("verb", "名字").next().is_none());
        assert!(mixed("adverb", "刚刚", "经常"));
        assert!(!mixed("adverb", "通常", "在某些时候"));
        assert!(mixed("noun", "青少年", "学生"));
        assert!(mixed("adjective", "有限的", "在线的"));
        assert!(!subtype("头部", "鼻子"));
        assert!(subtype("生物", "小狗"));
        let unique: BTreeSet<_> = AXES.iter().map(|a| (a.pos, a.name)).collect();
        assert_eq!(unique.len(), AXES.len());
        assert!(
            AXES.iter()
                .all(|a| a.members.len() >= 3 && !a.name.is_empty())
        );
    }
    #[test]
    #[should_panic(expected = "classification cycle")]
    fn malformed_taxonomy_fails_validation() {
        closure("甲\t乙\n乙\t甲");
    }
}
