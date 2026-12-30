use axum::{
    extract::{FromRequestParts, MatchedPath, Request, State},
    middleware::Next,
    response::Response,
};

use crate::{
    admin::{Admin, AdminAuth, AdminRepository, AdminRepositoryError, permissions},
    error::{AppError, ErrorCode},
    state::AppState,
};

pub(crate) async fn require_active_admin(
    state: &AppState,
    auth: &AdminAuth,
) -> Result<Admin, AppError> {
    auth.active_admin
        .get_or_try_init(|| load_active_admin(state, auth))
        .await
        .cloned()
}

pub(crate) async fn load_active_admin(
    state: &AppState,
    auth: &AdminAuth,
) -> Result<Admin, AppError> {
    let admin = AdminRepository::new(state.pool.clone())
        .get_by_id(&auth.subject)
        .await
        .map_err(map_admin_error)?;
    if admin.security_version != auth.security_version {
        return Err(AppError::unauthorized(
            ErrorCode::InvalidToken,
            "invalid token",
        ));
    }
    if !admin.is_active() {
        return Err(AppError::forbidden(ErrorCode::AccountDisabled, "forbidden"));
    }
    if admin.must_change_password {
        return Err(AppError::forbidden(
            ErrorCode::MustChangePassword,
            "password change required",
        ));
    }
    Ok(admin)
}

pub(crate) async fn require_super_admin(
    state: &AppState,
    auth: &AdminAuth,
) -> Result<Admin, AppError> {
    let admin = require_active_admin(state, auth).await?;
    if !admin.is_super_admin() {
        return Err(AppError::forbidden(
            ErrorCode::Forbidden,
            "super admin required",
        ));
    }
    Ok(admin)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoutePolicy {
    SessionFlow,
    ActiveSession,
    SuperAdmin,
    All(&'static [&'static str]),
    Any(&'static [&'static str]),
}

pub const ROUTE_POLICIES: &[(&str, &str, RoutePolicy)] = &[
    ("POST", "/dictation-batches", RoutePolicy::SuperAdmin),
    ("GET", "/dictation-batches", RoutePolicy::SuperAdmin),
    ("GET", "/dictation-bulk-approval", RoutePolicy::SuperAdmin),
    ("POST", "/dictation-bulk-approval", RoutePolicy::SuperAdmin),
    ("GET", "/dictation-batches/{id}", RoutePolicy::SuperAdmin),
    (
        "POST",
        "/dictation-batches/{id}/preflight",
        RoutePolicy::SuperAdmin,
    ),
    (
        "POST",
        "/dictation-batches/{id}/approve",
        RoutePolicy::SuperAdmin,
    ),
    (
        "POST",
        "/dictation-batches/{id}/pause",
        RoutePolicy::SuperAdmin,
    ),
    (
        "POST",
        "/dictation-batches/{id}/resume",
        RoutePolicy::SuperAdmin,
    ),
    (
        "POST",
        "/dictation-batches/{id}/revoke",
        RoutePolicy::SuperAdmin,
    ),
    (
        "POST",
        "/dictation-batches/{id}/review",
        RoutePolicy::SuperAdmin,
    ),
    (
        "GET",
        "/lexicon-next/entries/{id}/assessment",
        RoutePolicy::All(&["words.access"]),
    ),
    (
        "PUT",
        "/lexicon-next/entries/{id}/assessment",
        RoutePolicy::All(&["words.access", "words.review_assessment"]),
    ),
    (
        "GET",
        "/lexicon-next/entries/{id}/teaching-review-receipts",
        RoutePolicy::All(&["words.access", "words.review_assessment"]),
    ),
    (
        "POST",
        "/lexicon-next/entries/{id}/teaching-review-receipts",
        RoutePolicy::All(&["words.access", "words.review_assessment"]),
    ),
    (
        "GET",
        "/lexicon-next/entries/{id}/inbound-references",
        RoutePolicy::All(&["words.access"]),
    ),
    (
        "GET",
        "/lexicon-next/entries/{id}/publication",
        RoutePolicy::All(&["words.access"]),
    ),
    (
        "POST",
        "/lexicon-next/entries/{id}/publication-preview",
        RoutePolicy::All(&["words.access", "words.publish"]),
    ),
    (
        "POST",
        "/lexicon-next/entries/{id}/assistant-tasks",
        RoutePolicy::All(&["words.access", "words.edit", "sentences.access"]),
    ),
    (
        "GET",
        "/lexicon-next/entries/{id}/assistant-tasks/latest",
        RoutePolicy::All(&["words.access", "words.edit", "sentences.access"]),
    ),
    (
        "POST",
        "/lexicon-next/entries/{id}/assistant-tasks/{task_id}/retry",
        RoutePolicy::All(&["words.access", "words.edit", "sentences.access"]),
    ),
    (
        "POST",
        "/lexicon-next/entries/{id}/review-items/{review_item_id}/confirm",
        RoutePolicy::All(&["words.access", "words.edit", "sentences.access"]),
    ),
    (
        "POST",
        "/lexicon-next/entries/{id}/publications",
        RoutePolicy::All(&["words.access", "words.publish"]),
    ),
    // The handler also requires words.create for creation matching. Component
    // matching is read-only and available to editors without creation rights.
    (
        "POST",
        "/lexicon-next/entry-matches",
        RoutePolicy::All(&["words.access"]),
    ),
    (
        "POST",
        "/lexicon-next/detections",
        RoutePolicy::All(&["words.access", "words.create"]),
    ),
    (
        "GET",
        "/lexicon-next/workspace/entry-states",
        RoutePolicy::All(&["words.access"]),
    ),
    (
        "GET",
        "/lexicon-next/recognition/overview",
        RoutePolicy::Any(&["words.edit", "words.publish"]),
    ),
    (
        "GET",
        "/lexicon-next/recognition/items",
        RoutePolicy::Any(&["words.edit", "words.publish"]),
    ),
    (
        "GET",
        "/lexicon-next/recognition/options",
        RoutePolicy::Any(&["words.edit", "words.publish"]),
    ),
    (
        "POST",
        "/lexicon-next/recognition/batches",
        RoutePolicy::All(&["words.access", "words.edit"]),
    ),
    (
        "POST",
        "/lexicon-next/recognition/batches/{id}/step",
        RoutePolicy::All(&["words.access", "words.edit"]),
    ),
    (
        "POST",
        "/lexicon-next/recognition/batches/{id}/control",
        RoutePolicy::All(&["words.access", "words.edit"]),
    ),
    (
        "POST",
        "/lexicon-next/recognition/review",
        RoutePolicy::Any(&["words.edit", "words.publish"]),
    ),
    (
        "POST",
        "/lexicon-next/recognition/index",
        RoutePolicy::All(&["words.access", "words.edit"]),
    ),
    (
        "GET",
        "/lexicon-next/lookup-issues",
        RoutePolicy::All(&["words.access"]),
    ),
    (
        "PATCH",
        "/lexicon-next/lookup-issues/{id}",
        RoutePolicy::All(&["words.access", "words.edit"]),
    ),
    (
        "GET",
        "/lexicon-next/workspace/entries",
        RoutePolicy::All(&["words.access"]),
    ),
    (
        "GET",
        "/lexicon-next/workspace/entries/{id}",
        RoutePolicy::All(&["words.access"]),
    ),
    (
        "GET",
        "/lexicon-next/workspace/stats",
        RoutePolicy::All(&["words.access"]),
    ),
    (
        "GET",
        "/lexicon-next/workspace/creators",
        RoutePolicy::All(&["words.access"]),
    ),
    (
        "GET",
        "/lexicon-next/workspace/updaters",
        RoutePolicy::All(&["words.access"]),
    ),
    (
        "PATCH",
        "/lexicon-next/workspace/entries/{id}/annotation",
        RoutePolicy::All(&["words.edit"]),
    ),
    (
        "POST",
        "/lexicon-next/workspace/commands",
        RoutePolicy::All(&["words.access"]),
    ),
    (
        "GET",
        "/lexicon-next/entries",
        RoutePolicy::All(&["words.access"]),
    ),
    (
        "GET",
        "/lexicon-next/sentences",
        RoutePolicy::All(&["sentences.access"]),
    ),
    (
        "POST",
        "/lexicon-next/sentences",
        RoutePolicy::All(&["sentences.create"]),
    ),
    (
        "GET",
        "/lexicon-next/sentences/{id}",
        RoutePolicy::All(&["sentences.access"]),
    ),
    (
        "PUT",
        "/lexicon-next/sentences/{id}",
        RoutePolicy::All(&["sentences.edit"]),
    ),
    (
        "GET",
        "/lexicon-next/sentences/by-referencing-entry",
        RoutePolicy::All(&["sentences.access", "words.access"]),
    ),
    (
        "GET",
        "/lexicon-next/sentences/by-referencing-entry/{entry_id}",
        RoutePolicy::All(&["sentences.access", "words.access"]),
    ),
    (
        "GET",
        "/lexicon-next/sentence-referencing-entries",
        RoutePolicy::All(&["sentences.access", "words.access"]),
    ),
    (
        "GET",
        "/lexicon-next/studio",
        RoutePolicy::All(&["words.access", "words.edit"]),
    ),
    (
        "PUT",
        "/lexicon-next/studio",
        RoutePolicy::All(&["words.access", "words.edit"]),
    ),
    (
        "POST",
        "/lexicon-next/studio/yuque",
        RoutePolicy::All(&["words.access", "words.edit"]),
    ),
    (
        "POST",
        "/lexicon-next/studio/chat",
        RoutePolicy::All(&["words.access", "words.edit"]),
    ),
    (
        "GET",
        "/lexicon-next/studio/threads",
        RoutePolicy::All(&["words.access", "words.edit"]),
    ),
    (
        "GET",
        "/lexicon-next/studio/threads/{id}",
        RoutePolicy::All(&["words.access", "words.edit"]),
    ),
    (
        "GET",
        "/lexicon-next/studio/catalog",
        RoutePolicy::All(&["words.access", "words.edit"]),
    ),
    (
        "POST",
        "/lexicon-next/studio/changes",
        RoutePolicy::All(&["words.access", "words.edit"]),
    ),
    (
        "POST",
        "/lexicon-next/studio/estimate",
        RoutePolicy::All(&["words.access", "words.edit"]),
    ),
    (
        "POST",
        "/lexicon-next/studio/receipt",
        RoutePolicy::All(&["words.access", "words.edit"]),
    ),
    (
        "GET",
        "/lexicon-next/capabilities",
        RoutePolicy::All(&["words.access"]),
    ),
    (
        "GET",
        "/lexicon-next/draft-schema",
        RoutePolicy::All(&["words.access"]),
    ),
    (
        "POST",
        "/lexicon-next/test-fixtures/dialect-pair",
        RoutePolicy::All(&["words.access", "words.create"]),
    ),
    (
        "POST",
        "/lexicon-next/test-resources/copy-draft",
        RoutePolicy::All(&[
            "words.access",
            "words.create",
            "words.edit",
            "sentences.access",
            "sentences.create",
        ]),
    ),
    (
        "POST",
        "/lexicon-next/test-resources/multi-select-reviews",
        RoutePolicy::All(&["words.access"]),
    ),
    (
        "POST",
        "/lexicon-next/test-resources/practice",
        RoutePolicy::All(&["words.access", "words.create", "words.publish"]),
    ),
    (
        "POST",
        "/lexicon-next/test-resources/purge",
        RoutePolicy::All(&["words.access", "words.create"]),
    ),
    (
        "GET",
        "/lexicon-next/equivalent-catalog",
        RoutePolicy::All(&["words.access"]),
    ),
    (
        "POST",
        "/lexicon-next/entries",
        RoutePolicy::All(&["words.access", "words.create"]),
    ),
    (
        "GET",
        "/lexicon-next/entries/{id}",
        RoutePolicy::All(&["words.access"]),
    ),
    (
        "POST",
        "/lexicon-next/entries/{id}/generation",
        RoutePolicy::All(&["words.access", "words.edit"]),
    ),
    (
        "POST",
        "/lexicon-next/entries/{id}/generation/assistant",
        RoutePolicy::All(&["words.access", "words.edit"]),
    ),
    (
        "POST",
        "/lexicon-next/entries/{id}/generation/example-assistant",
        RoutePolicy::All(&["words.access", "words.edit", "sentences.access"]),
    ),
    (
        "POST",
        "/lexicon-next/entries/{id}/generation/candidates",
        RoutePolicy::All(&["words.access", "words.edit"]),
    ),
    (
        "POST",
        "/lexicon-next/entries/{id}/generation/dictionary-reference",
        RoutePolicy::All(&["words.access", "words.edit"]),
    ),
    (
        "PUT",
        "/lexicon-next/entries/{id}",
        RoutePolicy::All(&["words.access", "words.edit"]),
    ),
    (
        "GET",
        "/lexicon-next/entries/{id}/view",
        RoutePolicy::All(&["words.access"]),
    ),
    (
        "POST",
        "/lexicon/assistant/form-candidates",
        RoutePolicy::All(&["words.access", "words.edit"]),
    ),
    (
        "POST",
        "/lexicon/assistant/stream",
        RoutePolicy::All(&["words.access"]),
    ),
    (
        "POST",
        "/lexicon/assistant",
        RoutePolicy::All(&["words.access"]),
    ),
    (
        "GET",
        "/lexicon/assistant/capability",
        RoutePolicy::All(&["words.access"]),
    ),
    ("GET", "/chatgpt/setup", RoutePolicy::SuperAdmin),
    ("GET", "/chatgpt", RoutePolicy::SuperAdmin),
    ("POST", "/chatgpt/login", RoutePolicy::SuperAdmin),
    (
        "GET",
        "/chatgpt/login/{attempt_id}",
        RoutePolicy::SuperAdmin,
    ),
    (
        "DELETE",
        "/chatgpt/login/{attempt_id}",
        RoutePolicy::SuperAdmin,
    ),
    ("PUT", "/chatgpt/account", RoutePolicy::SuperAdmin),
    (
        "DELETE",
        "/chatgpt/accounts/{client_id}",
        RoutePolicy::SuperAdmin,
    ),
    ("GET", "/ai-models/probes", RoutePolicy::SuperAdmin),
    ("POST", "/ai-models/probes", RoutePolicy::SuperAdmin),
    ("GET", "/ai-models/model", RoutePolicy::SuperAdmin),
    ("PUT", "/ai-models/model", RoutePolicy::SuperAdmin),
    ("GET", "/ai-ledger", RoutePolicy::SuperAdmin),
    ("GET", "/ai-ledger/costs", RoutePolicy::SuperAdmin),
    ("GET", "/ai-ledger/cost-overview", RoutePolicy::SuperAdmin),
    (
        "GET",
        "/ai-ledger/deepseek-balance",
        RoutePolicy::SuperAdmin,
    ),
    (
        "GET",
        "/lexicon/entries/related-suggestions",
        RoutePolicy::All(&["words.access"]),
    ),
    (
        "GET",
        "/lexicon/entries/{id}/relation-meanings",
        RoutePolicy::All(&["words.access"]),
    ),
    (
        "GET",
        "/lexicon/entries/{id}/relation-senses",
        RoutePolicy::All(&["words.access"]),
    ),
    (
        "GET",
        "/wordlists/management",
        RoutePolicy::All(&["wordlists.access"]),
    ),
    (
        "GET",
        "/wordlists/catalog",
        RoutePolicy::All(&["wordlists.access"]),
    ),
    (
        "GET",
        "/wordlists/{id}",
        RoutePolicy::All(&["wordlists.access"]),
    ),
    (
        "GET",
        "/wordlists/{id}/items",
        RoutePolicy::All(&["wordlists.access"]),
    ),
    (
        "GET",
        "/wordlists/{id}/custom-audio",
        RoutePolicy::All(&["wordlists.access"]),
    ),
    (
        "GET",
        "/wordlists/{id}/custom-audio/{item_id}/{locale}",
        RoutePolicy::All(&["wordlists.access"]),
    ),
    (
        "POST",
        "/wordlists/{id}/visibility",
        RoutePolicy::All(&["wordlists.visibility"]),
    ),
    (
        "POST",
        "/wordlists/{id}/recommendation",
        RoutePolicy::All(&["wordlists.recommend"]),
    ),
    (
        "GET",
        "/wordlists/{id}/delete-impact",
        RoutePolicy::All(&["wordlists.delete"]),
    ),
    (
        "POST",
        "/wordlists/{id}/delete",
        RoutePolicy::All(&["wordlists.delete"]),
    ),
    ("GET", "/wordlists", RoutePolicy::All(&["wordlists.access"])),
    (
        "GET",
        "/wordlists/{id}/review-requests",
        RoutePolicy::All(&["wordlists.access"]),
    ),
    (
        "GET",
        "/wordlists/{id}/review-requests/{request_id}/items",
        RoutePolicy::All(&["wordlists.access"]),
    ),
    (
        "GET",
        "/wordlists/{id}/review-requests/{request_id}/custom-audio",
        RoutePolicy::All(&["wordlists.access"]),
    ),
    (
        "GET",
        "/wordlists/{id}/review-requests/{request_id}/custom-audio/{item_id}/{locale}",
        RoutePolicy::All(&["wordlists.access"]),
    ),
    (
        "POST",
        "/wordlists/{id}/review-requests/{request_id}/decision",
        RoutePolicy::All(&["wordlists.review"]),
    ),
    (
        "POST",
        "/wordlists/{id}/withdraw",
        RoutePolicy::All(&["wordlists.withdraw"]),
    ),
    (
        "GET",
        "/coins/accounts",
        RoutePolicy::All(&["coins.access"]),
    ),
    (
        "GET",
        "/coins/accounts/{owner_type}/{owner_id}/entries",
        RoutePolicy::All(&["coins.access"]),
    ),
    (
        "GET",
        "/coins/operations",
        RoutePolicy::All(&["coins.access"]),
    ),
    (
        "POST",
        "/coins/manual-credits",
        RoutePolicy::All(&["coins.credit"]),
    ),
    (
        "POST",
        "/coins/manual-credits/{operation_id}/reversal",
        RoutePolicy::All(&["coins.reverse"]),
    ),
    ("POST", "/auth/login", RoutePolicy::SessionFlow),
    ("POST", "/auth/login-code", RoutePolicy::SessionFlow),
    ("POST", "/auth/refresh", RoutePolicy::SessionFlow),
    ("POST", "/auth/activity", RoutePolicy::ActiveSession),
    ("HEAD", "/auth/refresh", RoutePolicy::SessionFlow),
    ("POST", "/auth/logout", RoutePolicy::SessionFlow),
    ("POST", "/auth/logout-all", RoutePolicy::SessionFlow),
    ("POST", "/auth/change-password", RoutePolicy::SessionFlow),
    ("GET", "/profile", RoutePolicy::ActiveSession),
    ("GET", "/dashboard/overview", RoutePolicy::ActiveSession),
    ("GET", "/me/coins/wallet", RoutePolicy::ActiveSession),
    ("GET", "/me/coins/entries", RoutePolicy::ActiveSession),
    ("PATCH", "/profile/preferences", RoutePolicy::ActiveSession),
    ("GET", "/admins", RoutePolicy::SuperAdmin),
    ("POST", "/admins", RoutePolicy::SuperAdmin),
    ("POST", "/admins/create-code", RoutePolicy::SuperAdmin),
    ("PATCH", "/admins/{admin_id}", RoutePolicy::SuperAdmin),
    (
        "PATCH",
        "/admins/{admin_id}/status",
        RoutePolicy::SuperAdmin,
    ),
    (
        "POST",
        "/admins/{admin_id}/reset-password",
        RoutePolicy::SuperAdmin,
    ),
    (
        "PATCH",
        "/admins/{admin_id}/lexicon-publication-permission",
        RoutePolicy::SuperAdmin,
    ),
    ("GET", "/permissions", RoutePolicy::SuperAdmin),
    (
        "GET",
        "/admins/{admin_id}/permissions",
        RoutePolicy::SuperAdmin,
    ),
    (
        "GET",
        "/permissions/{permission_key}/admins",
        RoutePolicy::SuperAdmin,
    ),
    (
        "POST",
        "/permission-changes/preview",
        RoutePolicy::SuperAdmin,
    ),
    ("POST", "/permission-changes", RoutePolicy::SuperAdmin),
    ("GET", "/permission-tags", RoutePolicy::SuperAdmin),
    ("POST", "/permission-tags", RoutePolicy::SuperAdmin),
    (
        "PATCH",
        "/permission-tags/{tag_id}",
        RoutePolicy::SuperAdmin,
    ),
    (
        "DELETE",
        "/permission-tags/{tag_id}",
        RoutePolicy::SuperAdmin,
    ),
    ("POST", "/permission-tag-changes", RoutePolicy::SuperAdmin),
    ("GET", "/permission-audits", RoutePolicy::SuperAdmin),
    (
        "GET",
        "/users/{id}/registration-region",
        RoutePolicy::All(&["users.read_registration_region"]),
    ),
    (
        "GET",
        "/users/{id}/coin-wallet",
        RoutePolicy::All(&["users.read_coin_balance"]),
    ),
    (
        "GET",
        "/users/{id}/coin-entries",
        RoutePolicy::All(&["users.read_coin_entries"]),
    ),
    (
        "GET",
        "/users/{id}/identity-documents",
        RoutePolicy::All(&["users.read_identity"]),
    ),
    (
        "GET",
        "/users/{id}/identity-documents/{file_id}",
        RoutePolicy::All(&["users.read_identity"]),
    ),
    ("GET", "/users", RoutePolicy::All(&["users.access"])),
    ("GET", "/users/{id}", RoutePolicy::All(&["users.access"])),
    ("PATCH", "/users/{id}", RoutePolicy::All(&["users.edit"])),
    (
        "PATCH",
        "/users/{id}/status",
        RoutePolicy::All(&["users.set_status"]),
    ),
    (
        "GET",
        "/teacher-applications",
        RoutePolicy::All(&["teacherapply.access"]),
    ),
    (
        "GET",
        "/teacher-applications/{id}",
        RoutePolicy::All(&["teacherapply.access"]),
    ),
    (
        "POST",
        "/teacher-applications/{id}/review",
        RoutePolicy::All(&["teacherapply.review"]),
    ),
    (
        "DELETE",
        "/users/{id}/teacher-certification",
        RoutePolicy::All(&["teacherapply.revoke"]),
    ),
    (
        "GET",
        "/teacher-certification/files/{id}",
        RoutePolicy::Any(&[
            "teacherapply.read_certificates",
            "teacherapply.read_identity",
        ]),
    ),
    (
        "GET",
        "/lexicon/taxonomies/{kind}",
        RoutePolicy::All(&["lexicon_settings.access"]),
    ),
    (
        "POST",
        "/lexicon/taxonomies/{kind}",
        RoutePolicy::All(&["lexicon_settings.edit_taxonomies"]),
    ),
    (
        "PATCH",
        "/lexicon/taxonomies/{kind}/{id}",
        RoutePolicy::All(&["lexicon_settings.edit_taxonomies"]),
    ),
    (
        "DELETE",
        "/lexicon/taxonomies/{kind}/{id}",
        RoutePolicy::All(&["lexicon_settings.delete"]),
    ),
    (
        "GET",
        "/settings/parts-of-speech",
        RoutePolicy::All(&["lexicon_settings.access"]),
    ),
    (
        "GET",
        "/settings/parts-of-speech/form-sharing",
        RoutePolicy::All(&["lexicon_settings.access"]),
    ),
    (
        "PUT",
        "/settings/parts-of-speech/form-sharing",
        RoutePolicy::All(&["lexicon_settings.edit_form_sharing"]),
    ),
    (
        "GET",
        "/settings/parts-of-speech/catalog",
        RoutePolicy::Any(&[
            "lexicon_settings.access",
            "words.access",
            "sentences.access",
        ]),
    ),
    (
        "GET",
        "/settings/parts-of-speech/{id}/sub-parts",
        RoutePolicy::All(&["lexicon_settings.access"]),
    ),
    (
        "GET",
        "/settings/form-types",
        RoutePolicy::Any(&[
            "lexicon_settings.access",
            "words.create",
            "words.edit",
            "words.associate",
            "sentences.create",
            "sentences.edit",
            "sentences.associate",
        ]),
    ),
    (
        "POST",
        "/settings/parts-of-speech",
        RoutePolicy::All(&["lexicon_settings.edit_basic"]),
    ),
    (
        "PATCH",
        "/settings/parts-of-speech/{id}",
        RoutePolicy::All(&["lexicon_settings.edit_basic"]),
    ),
    (
        "DELETE",
        "/settings/parts-of-speech/{id}",
        RoutePolicy::SuperAdmin,
    ),
    (
        "POST",
        "/settings/parts-of-speech/{id}/sub-parts",
        RoutePolicy::All(&["lexicon_settings.edit_sub"]),
    ),
    (
        "PATCH",
        "/settings/parts-of-speech/{id}/sub-parts/{sub_id}",
        RoutePolicy::All(&["lexicon_settings.edit_sub"]),
    ),
    (
        "DELETE",
        "/settings/parts-of-speech/{id}/sub-parts/{sub_id}",
        RoutePolicy::All(&["lexicon_settings.delete"]),
    ),
    (
        "POST",
        "/settings/form-types",
        RoutePolicy::All(&["lexicon_settings.edit_forms"]),
    ),
    (
        "PATCH",
        "/settings/form-types/{id}",
        RoutePolicy::All(&["lexicon_settings.edit_forms"]),
    ),
    (
        "DELETE",
        "/settings/form-types/{id}",
        RoutePolicy::All(&["lexicon_settings.delete"]),
    ),
    (
        "GET",
        "/lexicon/entries",
        RoutePolicy::All(&["words.access"]),
    ),
    (
        "GET",
        "/lexicon/entries/stats",
        RoutePolicy::All(&["words.access"]),
    ),
    (
        "GET",
        "/lexicon/entries/creators",
        RoutePolicy::All(&["words.access"]),
    ),
    (
        "GET",
        "/lexicon/entries/related-search",
        RoutePolicy::All(&["words.access"]),
    ),
    (
        "GET",
        "/lexicon/entries/{id}",
        RoutePolicy::All(&["words.access"]),
    ),
    (
        "GET",
        "/lexicon/entries/{id}/inbound-references",
        RoutePolicy::All(&["words.access"]),
    ),
    (
        "GET",
        "/lexicon/entries/{id}/publications",
        RoutePolicy::All(&["words.access"]),
    ),
    (
        "GET",
        "/lexicon/entries/{id}/publications/{publication_id}",
        RoutePolicy::All(&["words.access"]),
    ),
    (
        "GET",
        "/lexicon/surface-match-snapshots/{snapshot_id}",
        RoutePolicy::All(&["words.access"]),
    ),
    (
        "POST",
        "/lexicon/detections",
        RoutePolicy::Any(&["words.create"]),
    ),
    (
        "POST",
        "/lexicon/entries/component-targets/search",
        RoutePolicy::All(&["words.access"]),
    ),
    (
        "POST",
        "/lexicon/entries/{id}/steps/forms/impact",
        RoutePolicy::Any(&["words.create", "words.edit", "words.publish"]),
    ),
    (
        "POST",
        "/lexicon/entries/{id}/validate",
        RoutePolicy::Any(&["words.create", "words.edit", "words.publish"]),
    ),
    (
        "POST",
        "/lexicon/entries/{id}/publication-audio/check",
        RoutePolicy::All(&["words.access"]),
    ),
    (
        "POST",
        "/lexicon/entries/{id}/publication-audio/confirm",
        RoutePolicy::All(&["words.access", "words.publish"]),
    ),
    (
        "POST",
        "/lexicon/entries",
        RoutePolicy::All(&["words.create"]),
    ),
    (
        "PUT",
        "/lexicon/entries/{id}/steps/forms",
        RoutePolicy::All(&["words.edit"]),
    ),
    (
        "PUT",
        "/lexicon/entries/{id}/audio",
        RoutePolicy::All(&["words.edit"]),
    ),
    (
        "PUT",
        "/lexicon/entries/{id}/steps/meanings",
        RoutePolicy::Any(&["words.edit", "words.associate"]),
    ),
    (
        "PATCH",
        "/lexicon/entries/{id}/annotation",
        RoutePolicy::All(&["words.edit"]),
    ),
    (
        "PUT",
        "/lexicon/entries/{entry_id}/sentences/{sentence_id}/visibility",
        RoutePolicy::All(&["words.edit"]),
    ),
    (
        "POST",
        "/lexicon/entries/{id}/publications",
        RoutePolicy::All(&["words.publish"]),
    ),
    (
        "POST",
        "/lexicon/entries/publications/batch",
        RoutePolicy::Any(&["words.publish", "sentences.publish"]),
    ),
    (
        "POST",
        "/lexicon/entries/{id}/publications/{publication_id}/rollback",
        RoutePolicy::All(&["words.publish", "words.rollback"]),
    ),
    (
        "POST",
        "/lexicon/entries/{id}/publications/{publication_id}/restore-draft",
        RoutePolicy::All(&["words.rollback"]),
    ),
    (
        "POST",
        "/lexicon/entries/{id}/archive",
        RoutePolicy::All(&["words.archive"]),
    ),
    (
        "POST",
        "/lexicon/entries/archive-impact",
        RoutePolicy::All(&["words.archive"]),
    ),
    (
        "POST",
        "/lexicon/entries/archive-batch",
        RoutePolicy::All(&["words.archive"]),
    ),
    (
        "POST",
        "/lexicon/entries/{id}/restore",
        RoutePolicy::All(&["words.restore"]),
    ),
    (
        "POST",
        "/lexicon/entries/restore-batch",
        RoutePolicy::All(&["words.restore"]),
    ),
    ("DELETE", "/lexicon/entries/{id}", RoutePolicy::SuperAdmin),
    (
        "POST",
        "/lexicon/entries/delete-batch",
        RoutePolicy::SuperAdmin,
    ),
    (
        "GET",
        "/lexicon/sentences",
        RoutePolicy::Any(&["sentences.access", "sentences.read_published"]),
    ),
    (
        "GET",
        "/lexicon/sentences/{id}",
        RoutePolicy::Any(&["sentences.access", "sentences.read_published"]),
    ),
    (
        "GET",
        "/lexicon/sentences/{id}/publications",
        RoutePolicy::All(&["sentences.access"]),
    ),
    (
        "POST",
        "/lexicon/sentences/{id}/publication-audio/check",
        RoutePolicy::All(&["sentences.access"]),
    ),
    (
        "POST",
        "/lexicon/sentences/{id}/publication-audio/confirm",
        RoutePolicy::All(&["sentences.access", "sentences.publish"]),
    ),
    (
        "GET",
        "/lexicon/sentences/{id}/publications/{publication_id}",
        RoutePolicy::All(&["sentences.access"]),
    ),
    (
        "GET",
        "/lexicon/sentences/{id}/withdrawal-impact",
        RoutePolicy::All(&["sentences.access"]),
    ),
    (
        "GET",
        "/lexicon/sentences/targets",
        RoutePolicy::All(&["sentences.access", "words.access"]),
    ),
    (
        "POST",
        "/lexicon/sentences",
        RoutePolicy::All(&["sentences.create"]),
    ),
    (
        "PUT",
        "/lexicon/sentences/{id}",
        RoutePolicy::Any(&["sentences.edit", "sentences.associate"]),
    ),
    (
        "POST",
        "/lexicon/sentences/{id}/trash",
        RoutePolicy::SuperAdmin,
    ),
    (
        "POST",
        "/lexicon/sentences/{id}/untrash",
        RoutePolicy::SuperAdmin,
    ),
    ("DELETE", "/lexicon/sentences/{id}", RoutePolicy::SuperAdmin),
    (
        "POST",
        "/lexicon/sentences/{id}/publications",
        RoutePolicy::All(&["sentences.publish"]),
    ),
    (
        "POST",
        "/lexicon/sentences/{id}/publications/{publication_id}/rollback",
        RoutePolicy::All(&["sentences.rollback"]),
    ),
    (
        "POST",
        "/lexicon/sentences/{id}/withdraw",
        RoutePolicy::All(&["sentences.withdraw"]),
    ),
    (
        "POST",
        "/lexicon/sentences/{id}/restore",
        RoutePolicy::All(&["sentences.publish"]),
    ),
    (
        "GET",
        "/speech/voices",
        RoutePolicy::Any(&["words.access", "sentences.access", "speech.global_dubbing"]),
    ),
    (
        "POST",
        "/speech/resolve",
        RoutePolicy::Any(&["words.access", "sentences.access", "speech.global_dubbing"]),
    ),
    (
        "GET",
        "/speech/groups",
        RoutePolicy::Any(&["words.access", "sentences.access", "speech.global_dubbing"]),
    ),
    (
        "PUT",
        "/speech/groups",
        RoutePolicy::All(&["speech.global_dubbing"]),
    ),
    (
        "POST",
        "/speech/groups",
        RoutePolicy::All(&["speech.global_dubbing"]),
    ),
    (
        "PUT",
        "/speech/groups/order",
        RoutePolicy::All(&["speech.global_dubbing"]),
    ),
    (
        "PUT",
        "/speech/groups/{id}",
        RoutePolicy::All(&["speech.global_dubbing"]),
    ),
    (
        "GET",
        "/speech/audio-update-settings",
        RoutePolicy::All(&["speech.global_dubbing"]),
    ),
    (
        "PUT",
        "/speech/audio-update-settings",
        RoutePolicy::All(&["speech.global_dubbing"]),
    ),
    (
        "GET",
        "/speech/groups/{id}/audio-updates",
        RoutePolicy::All(&["speech.global_dubbing"]),
    ),
    (
        "GET",
        "/speech/audio-updates",
        RoutePolicy::All(&["speech.global_dubbing"]),
    ),
    (
        "POST",
        "/speech/audio-updates/{id}/cancel",
        RoutePolicy::All(&["speech.global_dubbing"]),
    ),
    (
        "POST",
        "/speech/audio-updates/{id}/retry",
        RoutePolicy::All(&["speech.global_dubbing"]),
    ),
    (
        "DELETE",
        "/speech/groups/{id}",
        RoutePolicy::All(&["speech.global_dubbing"]),
    ),
    (
        "GET",
        "/speech/library",
        RoutePolicy::Any(&["words.access", "sentences.access", "speech.global_dubbing"]),
    ),
    (
        "PUT",
        "/speech/library/{alias}/personal",
        RoutePolicy::Any(&["words.access", "sentences.access", "speech.global_dubbing"]),
    ),
    (
        "PUT",
        "/speech/library/{alias}/accent",
        RoutePolicy::All(&["speech.global_dubbing"]),
    ),
    (
        "POST",
        "/speech/library/{alias}/description/restore",
        RoutePolicy::All(&["speech.global_dubbing"]),
    ),
    (
        "PUT",
        "/speech/library/{alias}/description",
        RoutePolicy::All(&["speech.global_dubbing"]),
    ),
    (
        "POST",
        "/speech/audio",
        RoutePolicy::All(&["speech.generate"]),
    ),
    (
        "POST",
        "/speech/previews",
        RoutePolicy::All(&["speech.generate"]),
    ),
    (
        "GET",
        "/speech/previews/{hash}/content",
        RoutePolicy::All(&["speech.generate"]),
    ),
    (
        "POST",
        "/speech/ssml",
        RoutePolicy::All(&["speech.generate"]),
    ),
    (
        "POST",
        "/speech/previews/ssml",
        RoutePolicy::All(&["speech.generate"]),
    ),
    (
        "POST",
        "/lexicon/audio-assets/upload-url",
        RoutePolicy::All(&["speech.upload_audio"]),
    ),
    (
        "POST",
        "/lexicon/audio-assets",
        RoutePolicy::All(&["speech.upload_audio"]),
    ),
    (
        "PATCH",
        "/lexicon/audio-assets/{id}",
        RoutePolicy::All(&["speech.upload_audio"]),
    ),
    (
        "GET",
        "/lexicon/audio-assets/{id}/content",
        RoutePolicy::Any(&[
            "words.access",
            "sentences.access",
            "sentences.read_published",
        ]),
    ),
    (
        "GET",
        "/lexicon/audio-assets/{id}/url",
        RoutePolicy::Any(&[
            "words.access",
            "sentences.access",
            "sentences.read_published",
        ]),
    ),
];

pub fn route_policy(method: &str, path: &str) -> Option<RoutePolicy> {
    let path = path.strip_prefix("/api/v1/admin")?;
    ROUTE_POLICIES
        .iter()
        .find(|(verb, route, _)| *verb == method && *route == path)
        .or_else(|| {
            (method == "HEAD")
                .then(|| {
                    ROUTE_POLICIES
                        .iter()
                        .find(|(verb, route, _)| *verb == "GET" && *route == path)
                })
                .flatten()
        })
        .map(|(_, _, policy)| *policy)
}

pub(crate) async fn enforce_business_access(
    State(state): State<AppState>,
    path: MatchedPath,
    request: Request,
    next: Next,
) -> Result<Response, AppError> {
    if !path.as_str().starts_with("/api/v1/admin/") {
        return Ok(next.run(request).await);
    }
    let policy = route_policy(request.method().as_str(), path.as_str())
        .ok_or_else(|| AppError::forbidden(ErrorCode::Forbidden, "unregistered admin route"))?;
    if matches!(policy, RoutePolicy::SessionFlow) {
        return Ok(next.run(request).await);
    }
    let (mut parts, body) = request.into_parts();
    let auth = AdminAuth::from_request_parts(&mut parts, &state).await?;
    let authorization = permissions::load(&state, &auth).await?;
    match policy {
        RoutePolicy::SuperAdmin if !authorization.is_super_admin => {
            return Err(AppError::forbidden(
                ErrorCode::Forbidden,
                "super admin required",
            ));
        }
        RoutePolicy::All(keys) => {
            for key in keys {
                authorization.require(key)?;
            }
        }
        RoutePolicy::Any(keys) if !keys.iter().any(|key| authorization.has(key)) => {
            return Err(AppError::forbidden(
                ErrorCode::Forbidden,
                "permission required",
            ));
        }
        _ => {}
    }
    parts.extensions.insert(authorization);
    Ok(next.run(Request::from_parts(parts, body)).await)
}

fn map_admin_error(error: AdminRepositoryError) -> AppError {
    match error {
        AdminRepositoryError::NotFound => {
            AppError::unauthorized(ErrorCode::AdminNotFound, "admin not found")
        }
        other => AppError::internal(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use utoipa::OpenApi;

    #[test]
    fn actual_registered_routes_and_policies_match() {
        let sources = [
            (include_str!("router.rs"), ""),
            (include_str!("accounts/router.rs"), "/admins"),
            (include_str!("auth/router.rs"), "/auth"),
            (include_str!("permissions/handler.rs"), ""),
            (
                include_str!("../catalog/router.rs"),
                "/settings/parts-of-speech",
            ),
            (
                include_str!("../catalog/form_types.rs"),
                "/settings/form-types",
            ),
            (
                include_str!("../catalog/taxonomies/mod.rs"),
                "/lexicon/taxonomies",
            ),
            (include_str!("../lexicon/router.rs"), "/lexicon"),
            (include_str!("../lexicon_next/mod.rs"), "/lexicon-next"),
            (
                include_str!("../recognition/mod.rs"),
                "/lexicon-next/recognition",
            ),
            (include_str!("../question_bank/handler.rs"), ""),
            (include_str!("../speech/preview/router.rs"), "/speech"),
            (include_str!("../teacher_classes/mod.rs"), ""),
            (include_str!("../teacher_certification/mod.rs"), ""),
            (include_str!("../wordlists/custom_audio/handler.rs"), ""),
        ];
        let mut registered = BTreeSet::new();
        for (source, mount) in sources {
            let mut remaining = source;
            while let Some(start) = remaining.find(".route(") {
                remaining = &remaining[start + 7..];
                let mut depth = 1;
                let mut quoted = false;
                let mut escaped = false;
                let end = remaining
                    .char_indices()
                    .find_map(|(index, character)| {
                        if escaped {
                            escaped = false;
                            return None;
                        }
                        if quoted && character == '\\' {
                            escaped = true;
                            return None;
                        }
                        if character == '"' {
                            quoted = !quoted;
                        }
                        if !quoted {
                            if character == '(' {
                                depth += 1;
                            }
                            if character == ')' {
                                depth -= 1;
                            }
                        }
                        (depth == 0).then_some(index)
                    })
                    .expect("balanced route registration");
                let route = &remaining[..end];
                let path = route.split('"').nth(1).expect("literal route path");
                let path = if let Some(relative) = path.strip_prefix("/api/v1/admin") {
                    relative.to_owned()
                } else if path.starts_with("/api/") {
                    remaining = &remaining[end + 1..];
                    continue;
                } else {
                    format!("{mount}{}", if path == "/" { "" } else { path })
                };
                for method in [
                    "get", "post", "put", "patch", "delete", "head", "options", "trace",
                ] {
                    if route.contains(&format!("{method}(")) {
                        registered.insert((method.to_uppercase(), path.clone()));
                    }
                }
                remaining = &remaining[end + 1..];
            }
        }
        let expected: BTreeSet<_> = ROUTE_POLICIES
            .iter()
            .map(|(method, path, _)| (method.to_string(), path.to_string()))
            .collect();
        assert_eq!(
            registered, expected,
            "registered admin routes need an explicit policy and OpenAPI operation"
        );
    }

    #[test]
    fn every_admin_openapi_operation_has_an_explicit_policy() {
        let spec = serde_json::to_value(crate::openapi::ApiDoc::openapi()).unwrap();
        let mut actual = BTreeSet::new();
        for (path, item) in spec["paths"].as_object().unwrap() {
            if path.starts_with("/api/v1/admin/") {
                for method in item.as_object().unwrap().keys() {
                    if ["get", "head", "post", "put", "patch", "delete"].contains(&method.as_str())
                    {
                        assert!(
                            route_policy(&method.to_uppercase(), path).is_some(),
                            "missing policy: {method} {path}"
                        );
                        actual.insert((
                            method.to_uppercase(),
                            path.trim_start_matches("/api/v1/admin").to_owned(),
                        ));
                    }
                }
            }
        }
        let expected: BTreeSet<_> = ROUTE_POLICIES
            .iter()
            .map(|(method, path, _)| (method.to_string(), path.to_string()))
            .collect();
        assert_eq!(expected.len(), ROUTE_POLICIES.len(), "duplicate policies");
        // The previous URL is intentionally still routable, but only the
        // canonical path appears in the negotiated OpenAPI document.
        assert!(actual.contains(&(
            "GET".into(),
            "/lexicon/entries/{id}/relation-meanings".into()
        )));
        assert_eq!(
            route_policy(
                "GET",
                "/api/v1/admin/lexicon/entries/{id}/relation-meanings"
            ),
            route_policy("GET", "/api/v1/admin/lexicon/entries/{id}/relation-senses")
        );
        let mut documented = expected;
        assert!(documented.remove(&("GET".into(), "/lexicon/entries/{id}/relation-senses".into())));
        assert_eq!(actual, documented);
        for (_, _, policy) in ROUTE_POLICIES {
            if let RoutePolicy::All(keys) | RoutePolicy::Any(keys) = policy {
                for key in *keys {
                    assert!(
                        permissions::catalog::definition(key).is_some(),
                        "unknown route permission: {key}"
                    );
                }
            }
        }
        assert!(route_policy("GET", "/api/v1/admin/new-unregistered-route").is_none());
        assert!(route_policy("HEAD", "/api/v1/admin/lexicon/entries").is_some());
    }
}
