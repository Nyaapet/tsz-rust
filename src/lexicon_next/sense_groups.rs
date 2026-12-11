use super::model::NextDraft;
use std::collections::HashMap;

pub(super) fn has_subtitles(draft: &NextDraft) -> bool {
    draft
        .sense_groups
        .iter()
        .flatten()
        .any(|group| group.subtitle_zh.is_some() || group.subtitle_en.is_some())
}

pub(super) fn strip_subtitles(draft: &mut NextDraft) {
    for group in draft.sense_groups.iter_mut().flatten() {
        group.subtitle_zh = None;
        group.subtitle_en = None;
    }
}

pub(super) fn prepare_subtitles(draft: &mut NextDraft, previous: &NextDraft, negotiated: bool) {
    if negotiated {
        for group in draft.sense_groups.iter_mut().flatten() {
            for subtitle in [&mut group.subtitle_zh, &mut group.subtitle_en] {
                *subtitle = subtitle
                    .take()
                    .map(|value| value.trim().to_owned())
                    .filter(|value| !value.is_empty());
            }
        }
    } else {
        let saved: HashMap<_, _> = previous
            .sense_groups
            .iter()
            .flatten()
            .map(|group| (group.id, group))
            .collect();
        for group in draft.sense_groups.iter_mut().flatten() {
            if let Some(previous) = saved.get(&group.id) {
                group.subtitle_zh = previous.subtitle_zh.clone();
                group.subtitle_en = previous.subtitle_en.clone();
            }
        }
    }
}
