use super::dto::LearningCapabilities;
use crate::state::AppState;
use axum::{Json, Router, routing::get};
pub fn router() -> Router<AppState> {
    Router::new().route("/api/v1/me/learning-capabilities", get(capabilities))
}
#[utoipa::path(get,path="/api/v1/me/learning-capabilities",tag="learning_plans",security(("bearer_auth"=[])),responses((status=200,description="支持的学习题型",body=LearningCapabilities),(status=401,description="需要登录")))]
pub async fn capabilities(
    axum::extract::State(state): axum::extract::State<AppState>,
    _auth: crate::auth::extract::AuthUser,
    headers: axum::http::HeaderMap,
) -> Json<LearningCapabilities> {
    let mut question_types = vec!["spelling_zh_to_en".into(), super::learning::CHOICE.into()];
    if super::learning::meaning_choice_capable(&headers) {
        question_types.push(super::learning::CHOICE_EN_TO_ZH.into());
    }
    let structured = super::learning::structured_capable(&headers);
    if structured {
        question_types.extend([
            super::learning::MULTI_SELECT.into(),
            super::learning::FORM_SPELLING.into(),
        ]);
    }
    let handwriting_supported =
        state.handwriting.is_some() && crate::learning_tasks::handwriting::supported(&headers);
    if handwriting_supported {
        question_types.push(crate::learning_tasks::handwriting::KIND.into());
    }
    if state.follow_along_speech.is_some()
        && crate::learning_tasks::plans::mixed_follow_along_capable(&headers)
    {
        question_types.push("follow_along".into());
    }
    if state.translation_reviewer.is_some() && crate::learning_tasks::translation::capable(&headers)
    {
        question_types.push(crate::learning_tasks::translation::KIND.into());
    }
    let dictation = crate::learning_tasks::skills::dictation_enabled(&state, &headers)
        .await
        .unwrap_or(false);
    Json(LearningCapabilities {
        practice_features: super::learning::practice_config_capable(&headers).then(|| {
            let mut features = vec![
                "mixed_types_v1".into(),
                "resume_wordlist_v1".into(),
                "choice_explanation_v1".into(),
            ];
            if state.learning_skills_enabled
                && crate::learning_tasks::skills::capable(&headers)
                && headers
                    .get("x-tsz-learning-capabilities")
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|s| s.split(',').any(|k| k.trim() == "skill-text-v1"))
            {
                features.push("skill_text_v1".into());
                if dictation {
                    features.push("dictation_v1".into());
                }
            }
            if headers
                .get("x-tsz-learning-capabilities")
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.split(',').any(|k| k.trim() == "class-task-v2"))
            {
                features.push("class_task_v2".into());
            }
            if handwriting_supported {
                features.push("spelling_handwriting_v1".into());
            }
            features
        }),
        choice_policies: super::learning::strict_capable(&headers).then(|| {
            let mut policies = vec![super::learning::STRICT_POLICY.into()];
            if super::learning::practice_config_capable(&headers) {
                policies.push(super::learning::MIXED_POLICY.into());
            }
            if structured {
                policies.extend([
                    super::learning::MULTI_SINGLE_POLICY.into(),
                    super::learning::MULTI_SINGLE_SPELLING_POLICY.into(),
                ]);
            }
            policies
        }),
        practice_modes: crate::learning_tasks::mastery::capable(&headers).then(|| {
            let mut modes = vec![crate::learning_tasks::mastery::MODE.into()];
            if state.learning_skills_enabled && crate::learning_tasks::skills::capable(&headers) {
                modes.push(crate::learning_tasks::skills::MODE.into());
            }
            if crate::learning_tasks::adaptive::capable(&headers) {
                modes.push(crate::learning_tasks::adaptive::MODE.into());
            }
            modes
        }),
        question_types,
    })
}
