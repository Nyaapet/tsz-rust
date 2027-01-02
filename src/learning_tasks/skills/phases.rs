use super::SkillKind;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum PhaseKind {
    FollowAlong,
    SingleChoice,
    Dictation,
    MultiSelect,
    Translation,
}

pub(crate) const PHASE_ORDER: [PhaseKind; 5] = [
    PhaseKind::FollowAlong,
    PhaseKind::SingleChoice,
    PhaseKind::Dictation,
    PhaseKind::MultiSelect,
    PhaseKind::Translation,
];

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct PhasePlan {
    pub kind: PhaseKind,
    pub positions: Vec<usize>,
}

pub(crate) fn canonical_phase_order(selected: &[SkillKind]) -> Vec<PhaseKind> {
    PHASE_ORDER
        .into_iter()
        .filter(|kind| {
            selected
                .iter()
                .any(|selected| *kind == PhaseKind::from(*selected))
        })
        .collect()
}

pub(crate) fn plan_phases(
    candidates: &[(PhaseKind, usize)],
    selected: &[SkillKind],
    per_phase_limit: usize,
) -> Vec<PhasePlan> {
    canonical_phase_order(selected)
        .into_iter()
        .filter_map(|kind| {
            let positions = candidates
                .iter()
                .filter_map(|(candidate_kind, position)| {
                    (*candidate_kind == kind).then_some(*position)
                })
                .take(per_phase_limit)
                .collect::<Vec<_>>();
            (!positions.is_empty()).then_some(PhasePlan { kind, positions })
        })
        .collect()
}

pub(crate) fn plan_scoped_phases(
    candidates: &[(PhaseKind, String, usize)],
    selected: &[SkillKind],
    scope_limit: usize,
) -> Vec<PhasePlan> {
    let mut scope = std::collections::HashSet::new();
    for (_, word, _) in candidates {
        if scope.len() >= scope_limit {
            break;
        }
        scope.insert(word.clone());
    }
    canonical_phase_order(selected)
        .into_iter()
        .filter_map(|kind| {
            let positions = candidates
                .iter()
                .filter_map(|(candidate_kind, word, position)| {
                    (*candidate_kind == kind && scope.contains(word)).then_some(*position)
                })
                .collect::<Vec<_>>();
            (!positions.is_empty()).then_some(PhasePlan { kind, positions })
        })
        .collect()
}

pub(crate) fn scoped_word_limit(selected: &[SkillKind], total_limit: usize) -> usize {
    let phase_count = selected
        .iter()
        .map(|kind| PhaseKind::from(*kind))
        .collect::<std::collections::HashSet<_>>()
        .len()
        .max(1);
    if phase_count == 1 {
        return total_limit;
    }
    total_limit.div_ceil(phase_count).max(1)
}

impl From<SkillKind> for PhaseKind {
    fn from(value: SkillKind) -> Self {
        match value {
            SkillKind::FollowAlong => Self::FollowAlong,
            SkillKind::SingleChoice => Self::SingleChoice,
            SkillKind::MultiSelect => Self::MultiSelect,
            SkillKind::Translation => Self::Translation,
            SkillKind::Spelling => Self::Dictation,
        }
    }
}

impl PhaseKind {
    pub(crate) fn parse(value: &str) -> Option<Self> {
        match value {
            "follow_along" => Some(Self::FollowAlong),
            "single_choice" | "choice" => Some(Self::SingleChoice),
            "dictation" => Some(Self::Dictation),
            "multi_select" => Some(Self::MultiSelect),
            "translation" => Some(Self::Translation),
            "spelling" => Some(Self::Dictation),
            _ => None,
        }
    }

    pub(crate) fn index(self) -> usize {
        PHASE_ORDER
            .iter()
            .position(|candidate| *candidate == self)
            .expect("phase kind must be in the phase order")
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::FollowAlong => "follow_along",
            Self::SingleChoice => "single_choice",
            Self::Dictation => "dictation",
            Self::MultiSelect => "multi_select",
            Self::Translation => "translation",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_phase_order_ignores_input_order_and_duplicates() {
        let selected = [
            SkillKind::Translation,
            SkillKind::SingleChoice,
            SkillKind::FollowAlong,
            SkillKind::SingleChoice,
        ];
        assert_eq!(
            canonical_phase_order(&selected),
            vec![
                PhaseKind::FollowAlong,
                PhaseKind::SingleChoice,
                PhaseKind::Translation
            ]
        );
    }

    #[test]
    fn spelling_materializes_as_the_dictation_phase() {
        assert_eq!(PhaseKind::from(SkillKind::Spelling), PhaseKind::Dictation);
        assert_eq!(PhaseKind::Dictation.name(), "dictation");
    }

    #[test]
    fn empty_type_is_skipped_without_empty_summary() {
        let candidates = [(PhaseKind::FollowAlong, 0), (PhaseKind::Translation, 1)];
        let selected = [SkillKind::FollowAlong, SkillKind::Translation];
        let plans = plan_phases(&candidates, &selected, 20);
        assert_eq!(
            plans,
            vec![
                PhasePlan {
                    kind: PhaseKind::FollowAlong,
                    positions: vec![0]
                },
                PhasePlan {
                    kind: PhaseKind::Translation,
                    positions: vec![1]
                }
            ]
        );
    }

    #[test]
    fn each_phase_keeps_same_scope_and_stable_position_order() {
        let candidates = [
            (PhaseKind::Translation, 9),
            (PhaseKind::SingleChoice, 2),
            (PhaseKind::Translation, 4),
            (PhaseKind::SingleChoice, 7),
        ];
        let selected = [SkillKind::SingleChoice, SkillKind::Translation];
        let plans = plan_phases(&candidates, &selected, 10);
        assert_eq!(plans[0].kind, PhaseKind::SingleChoice);
        assert_eq!(plans[0].positions, vec![2, 7]);
        assert_eq!(plans[1].kind, PhaseKind::Translation);
        assert_eq!(plans[1].positions, vec![9, 4]);
    }

    #[test]
    fn scoped_phases_reuse_the_same_words_for_each_available_type() {
        let candidates = [
            (PhaseKind::SingleChoice, "apple".into(), 0),
            (PhaseKind::Translation, "apple".into(), 1),
            (PhaseKind::SingleChoice, "orange".into(), 2),
            (PhaseKind::Translation, "orange".into(), 3),
        ];
        let plans = plan_scoped_phases(
            &candidates,
            &[SkillKind::Translation, SkillKind::SingleChoice],
            2,
        );
        assert_eq!(plans.len(), 2);
        assert_eq!(plans[0].kind, PhaseKind::SingleChoice);
        assert_eq!(plans[0].positions, vec![0, 2]);
        assert_eq!(plans[1].kind, PhaseKind::Translation);
        assert_eq!(plans[1].positions, vec![1, 3]);
    }
}
