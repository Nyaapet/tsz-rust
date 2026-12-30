//! OpenAPI 文档聚合入口。
//!
//! 规范（往上加接口时照此办理）：
//! 1. handler 上加 `#[utoipa::path(...)]`，写清 method / path / tag / responses；
//!    带鉴权的接口再加 `security(("bearer_auth" = []))`。
//! 2. 请求/响应 DTO（`XxxRequest` / `XxxResponse`）加 `#[derive(ToSchema)]`。
//! 3. 把 handler 登记到下面 `paths(...)`，把 DTO 登记到 `components(schemas(...))`。
//! 4. path 里的 `path = "..."` 要带上 nest 前缀（如 `/api/v1/auth/me`），
//!    因为 utoipa 不感知 axum 的 `.nest()`，前缀得手写全。

use utoipa::{
    Modify, OpenApi,
    openapi::{
        Content, Ref, RefOr,
        path::Operation,
        schema::Schema,
        security::{HttpAuthScheme, HttpBuilder, SecurityScheme},
    },
};

/// 全局 API 文档。新增接口只需在 `paths` / `components.schemas` 两处登记。
#[derive(OpenApi)]
#[openapi(
    info(
        title = "tsz-rust API",
        version = "0.1.0",
        description = "tsz 核心服务（Rust 版）接口文档。可选本地化协议：/api/v1（能力目录除外）请求同时携带 X-TSZ-Localization: v1 与 Accept-Language；缺少标记保持原响应。按 Web/Admin 目录协商，非法、不支持或停用语言回退目录默认值。本地化 Problem Details 只改变 title/detail，稳定 code/type/status/field/meta 与重试语义不变；未知安全说明保持原文。通知按当前请求语言读取时呈现，可附加 localized。实际本地化响应携带 Content-Language 与 private, no-store；API Vary 包含 X-TSZ-Localization, Accept-Language。"
    ),
    modifiers(
        &SecurityAddon,
        &AssignmentSchemaAddon,
        &StartResponseSchemaAddon,
        &ProblemDetailsAddon,
        &DetectionSnapshotSchemaAddon,
        &SmartLexiconV3SchemaAddon
    ),
    paths(
        crate::dictation_batches::handler::create,
        crate::dictation_batches::handler::list,
        crate::dictation_batches::handler::get,
        crate::dictation_batches::handler::preflight,
        crate::dictation_batches::handler::approve,
        crate::dictation_batches::handler::bulk_plan,
        crate::dictation_batches::handler::bulk_approve,
        crate::dictation_batches::handler::pause,
        crate::dictation_batches::handler::resume,
        crate::dictation_batches::handler::revoke,
        crate::dictation_batches::handler::review,
        crate::i18n::capabilities,
        crate::user::preferences::get,
        crate::user::preferences::update,
        crate::lexicon::assistant::ask,
        crate::lexicon::assistant::candidates::generate,
        crate::lexicon::assistant::ask_stream,
        crate::lexicon::assistant::capability,
        crate::admin::ai_ledger::list,
        crate::admin::ai_models::probe_report,
        crate::admin::ai_models::start_probes,
        crate::admin::ai_models::current_model,
        crate::admin::ai_models::select_model,
        crate::admin::chatgpt::setup,
        crate::admin::chatgpt::accounts,
        crate::admin::chatgpt::login,
        crate::admin::chatgpt::login_status,
        crate::admin::chatgpt::cancel_login,
        crate::admin::chatgpt::use_account,
        crate::admin::chatgpt::logout,
        crate::admin::ai_ledger::costs,
        crate::admin::ai_ledger::cost_overview,
        crate::admin::ai_ledger::deepseek_balance,
        crate::question_bank::handler::capabilities,

        crate::learning_memory::handler::overview,
        crate::learning_memory::handler::enrollment,
        crate::learning_memory::handler::items,
        crate::learning_memory::handler::pause,
        crate::learning_memory::handler::start,
        crate::learning_memory::handler::detail,
        crate::learning_memory::handler::answer,
        crate::learning_memory::handler::reveal,
        crate::dictionary::handler::search,
        crate::dictionary::handler::lookup,
        crate::dictionary::handler::suggest,
        crate::dictionary::handler::feedback,
        crate::dictionary::issues::list,
        crate::dictionary::issues::update,
        crate::dictionary::handler::detail,
        crate::dictionary::handler::audio,
        crate::lexicon::related_suggestions::suggest,
        crate::lexicon::related_suggestions::senses,
        crate::check_ins::month,
        crate::check_ins::detail,
        crate::learning_tasks::plans::handler::preview,
        crate::learning_tasks::plans::handler::create,
        crate::learning_tasks::plans::handler::list,
        crate::learning_tasks::plans::handler::featured,
        crate::learning_tasks::plans::study::overview,
        crate::learning_tasks::plans::study::tasks,
        crate::learning_tasks::plans::study::class_detail,
        crate::learning_tasks::plans::handler::detail,
        crate::learning_tasks::plans::handler::rename,
        crate::learning_tasks::plans::handler::archive,
        crate::learning_tasks::plans::handler::start,
        crate::learning_tasks::plans::handler::history,
        crate::learning_tasks::plans::handler::cycle_preview,
        crate::learning_tasks::plans::handler::cycle_create,
        crate::learning_tasks::plans::handler::cycles,
        crate::learning_tasks::progress::wordlist_progress,
        crate::learning_tasks::handler::preview,
        crate::learning_tasks::handler::create,
        crate::learning_tasks::handler::list,
        crate::learning_tasks::handler::detail,
        crate::learning_tasks::handler::rename,
        crate::learning_tasks::handler::archive,
        crate::learning_tasks::handler::start,
        crate::learning_tasks::handler::history,
        crate::learning_tasks::handler::get_run,
        crate::learning_tasks::handler::get_questions,
        crate::learning_tasks::handler::answer,
        crate::learning_tasks::skills::remedies::next,
        crate::learning_tasks::skills::remedies::submit,
        crate::learning_tasks::choice_explanation::read,
        crate::learning_tasks::translation::steps::submit,
        crate::learning_tasks::translation::steps::remedy::submit,
        crate::learning_tasks::audio::read,
        crate::learning_tasks::audio::practice_audio,
        crate::recognition::admin::index,
        crate::recognition::admin::overview,
        crate::recognition::admin::create,
        crate::recognition::admin::items,
        crate::recognition::admin::options,
        crate::recognition::admin::control,
        crate::recognition::admin::step,
        crate::recognition::admin::review,
        crate::recognition::student::open,
        crate::recognition::student::answer,
        crate::recognition::student::advance,
        crate::follow_along::entry,
        crate::follow_along::availability,
        crate::follow_along::start,
        crate::follow_along::run,
        crate::follow_along::audio,
        crate::follow_along::assess,
        crate::follow_along::cancel,
        crate::follow_along::task_audio,
        crate::follow_along::task_assess,
        crate::follow_along::task_cancel,
        crate::follow_along::advance,
        crate::follow_along::finish,
        crate::learning_tasks::handwriting::recognize,
        crate::learning_tasks::handler::reward_day,

        crate::wordlists::interactions::stats,
        crate::wordlists::interactions::states,
        crate::wordlists::interactions::set,
        crate::wordlists::interactions::favorites,
        crate::wordlists::tips::receipt,
        crate::wordlists::tips::create,
        crate::wordlists::tips::history,
        crate::wordlists::tips::tip_states,
        crate::wordlists::handler::submit,
        crate::wordlists::handler::withdraw,
        crate::wordlists::handler::reviews,
        crate::wordlists::admin_handler::list,
        crate::wordlists::admin_handler::management_list,
        crate::wordlists::admin_handler::detail,
        crate::wordlists::admin_handler::current_items,
        crate::wordlists::admin_handler::catalog,
        crate::wordlists::admin_handler::visibility,
        crate::wordlists::admin_handler::recommend,
        crate::wordlists::admin_handler::delete_impact,
        crate::wordlists::admin_handler::delete,
        crate::wordlists::handler::recommended,
        crate::wordlists::handler::publish,
        crate::wordlists::admin_handler::reviews,
        crate::wordlists::admin_handler::items,
        crate::wordlists::admin_handler::decision,
        crate::wordlists::admin_handler::withdraw,

        crate::wordlists::handler::public_list,
        crate::wordlists::handler::public_detail,
        crate::wordlists::handler::public_items,
        crate::wordlists::handler::public_availability,
        crate::wordlists::handler::my_availability,
        crate::wordlists::handler::my_list,
        crate::wordlists::handler::my_detail,
        crate::wordlists::handler::my_items,
        crate::wordlists::custom_audio::handler::owner_statuses,
        crate::wordlists::custom_audio::handler::public_statuses,
        crate::wordlists::custom_audio::handler::admin_statuses,
        crate::wordlists::custom_audio::handler::review_statuses,
        crate::wordlists::custom_audio::handler::owner_url,
        crate::wordlists::custom_audio::handler::public_url,
        crate::wordlists::custom_audio::handler::admin_url,
        crate::wordlists::custom_audio::handler::review_url,
        crate::wordlists::library::select,
        crate::wordlists::library::list,
        crate::wordlists::library::folder,
        crate::wordlists::library::rename,
        crate::wordlists::library::preview,
        crate::wordlists::library::apply,
        crate::wordlists::handler::create,
        crate::wordlists::handler::update,
        crate::wordlists::handler::edit,
        crate::wordlists::handler::catalog,
        crate::wordlists::handler::suggestions,
        crate::wordlists::handler::import_matches,
        crate::invitations::handler::overview,
        crate::invitations::handler::create_code,
        crate::invitations::handler::records,
        crate::account_deletion::handler::get,
        crate::account_deletion::handler::create,
        crate::account_deletion::handler::cancel,
        crate::admin::accounts::user_resources::registration_region,
        crate::admin::accounts::user_resources::wallet,
        crate::admin::accounts::user_resources::entries,
        crate::admin::accounts::user_resources::identity_documents,
        crate::admin::accounts::user_resources::identity_file,
        crate::dashboard::handler::overview,
        crate::coins::admin_handler::accounts,
        crate::coins::admin_handler::entries,
        crate::coins::admin_handler::credit,
        crate::coins::admin_handler::reverse,
        crate::coins::admin_handler::operations,
        crate::coins::handler::user_wallet,
        crate::coins::login_reward::claim,
        crate::coins::handler::user_entries,
        crate::coins::handler::admin_wallet,
        crate::coins::handler::admin_entries,
        crate::avatar::handler::create_upload,
        crate::avatar::handler::confirm,
        crate::avatar::handler::read_public,
        crate::teacher_classes::handler::classes,
        crate::teacher_classes::handler::wordlist_selection,
        crate::teacher_classes::handler::wordlist_matches,
        crate::teacher_classes::handler::name_suggestions,
        crate::teacher_classes::handler::lookup,
        crate::teacher_classes::handler::apply,
        crate::teacher_classes::handler::mine,
        crate::teacher_classes::handler::joined_classes,
        crate::teacher_classes::handler::student_class,
        crate::teacher_classes::handler::student_class_tasks,
        crate::teacher_classes::handler::student_class_task,
        crate::teacher_classes::handler::student_class_sources,
        crate::teacher_classes::handler::student_class_reading,
        crate::teacher_classes::handler::student_source_items,
        crate::teacher_classes::handler::student_class_members,
        crate::teacher_classes::handler::leave_class,
        crate::teacher_classes::handler::applications,
        crate::teacher_classes::handler::review,
        crate::teacher_classes::handler::members,
        crate::teacher_classes::handler::remove,
        crate::teacher_classes::handler::study,
        crate::teacher_classes::handler::sources,
        crate::teacher_classes::handler::source,
        crate::teacher_classes::handler::source_items,
        crate::teacher_classes::handler::preview_sources,
        crate::teacher_classes::handler::save_sources,
        crate::teacher_classes::handler::tasks,
        crate::teacher_classes::handler::task_question_types,
        crate::teacher_classes::handler::task,
        crate::teacher_classes::handler::preview_task,
        crate::teacher_classes::handler::preview_members,
        crate::teacher_classes::handler::end_task,
        crate::teacher_classes::remedies::next,
        crate::teacher_classes::remedies::submit,
        crate::teacher_classes::remedies::dictation_audio,
        crate::teacher_classes::remedies::remedy_audio,
        crate::teacher_classes::translation::get_remedy,
        crate::teacher_classes::translation::submit_remedy,
        crate::follow_along::class_remedy_audio,
        crate::follow_along::class_remedy_assess,
        crate::follow_along::class_remedy_cancel,
        crate::teacher_classes::handler::publish,
        crate::teacher_classes::handler::work,
        crate::teacher_classes::handler::next,
        crate::teacher_classes::handler::answer,
        crate::teacher_classes::translation::get,
        crate::teacher_classes::translation::submit,
        crate::follow_along::class_audio,
        crate::follow_along::class_assess,
        crate::follow_along::class_cancel,

        crate::teacher_classes::handler::create_class,
        crate::teacher_classes::handler::class_detail,
        crate::teacher_classes::handler::update_class_campus,
        crate::teacher_certification::handler::mine,
        crate::teacher_certification::handler::submit,
        crate::teacher_certification::handler::list,
        crate::teacher_certification::handler::own_detail,
        crate::teacher_certification::handler::admin_detail,
        crate::teacher_certification::handler::review,
        crate::teacher_certification::handler::revoke,
        crate::teacher_certification::handler::notifications,
        crate::teacher_certification::events::subscribe,
        crate::teacher_certification::handler::read_notification,
        crate::teacher_certification::handler::read_all_notifications,
        crate::teacher_certification::files::upload,
        crate::teacher_certification::files::read_own,
        crate::teacher_certification::files::read_admin,
        crate::teacher_certification::files::remove,
        crate::lexicon::shared_sentences::list,
        crate::lexicon::shared_sentences::get,
        crate::lexicon::shared_sentences::create,
        crate::lexicon::shared_sentences::update,
        crate::lexicon::shared_sentences::delete,
        crate::lexicon::shared_sentences::trash::archive,
        crate::lexicon::shared_sentences::trash::restore,
        crate::lexicon::shared_sentences::targets,
        crate::lexicon::shared_sentences::publication::publish,
        crate::lexicon::shared_sentences::publication::rollback,
        crate::lexicon::shared_sentences::publication::impact,
        crate::lexicon::shared_sentences::publication::withdraw,
        crate::lexicon::shared_sentences::publication::restore,
        crate::lexicon::shared_sentences::reading::history,
        crate::lexicon::shared_sentences::reading::historical,
        crate::lexicon::shared_sentences::visibility::set_visibility,

        crate::user::handler::me,
        crate::user::handler::update_profile,
        crate::user::handler::update_learning_settings,
        crate::user::handler::initialize_learning_settings,
        crate::user::handler::promote,
        crate::learning_tasks::plans::starter::course,
        crate::learning_tasks::plans::starter::practice,
        crate::user::handler::update_learning_variant,
        // auth 域
        crate::auth::handler::login,
        crate::auth::handler::login_otp,
        crate::auth::handler::refresh_token,
        crate::auth::handler::refresh_recovery,
        crate::auth::handler::logout,
        crate::auth::handler::me,
        crate::auth::handler::register,
        crate::auth::handler::request_account_deletion_code,
        crate::auth::handler::confirm_account_deletion,
        crate::auth::security::verification_code,
        crate::auth::security::bind_code,
        crate::auth::security::bind,
        crate::auth::security::unbind,
        crate::auth::security::forgot_password,
        crate::auth::security::reset_password,
        crate::auth::security::change_password,
        // otp 域
        crate::otp::handler::send_otp,
        // admin 域
        crate::admin::auth::handler::admin_login,
        crate::admin::auth::handler::admin_refresh,
        crate::admin::auth::handler::admin_refresh_recovery,
        crate::admin::auth::handler::admin_activity,
        crate::admin::auth::handler::admin_login_code,
        crate::admin::auth::handler::admin_logout,
        crate::admin::auth::handler::admin_logout_all,
        crate::admin::auth::handler::change_password,
        crate::admin::permissions::handler::list,
        crate::admin::permissions::handler::admin_permissions,
        crate::admin::permissions::handler::granted_admins,
        crate::admin::permissions::handler::preview,
        crate::admin::permissions::handler::apply,
        crate::admin::permissions::handler::list_tags,
        crate::admin::permissions::handler::create_tag,
        crate::admin::permissions::handler::rename_tag,
        crate::admin::permissions::handler::delete_tag,
        crate::admin::permissions::handler::change_tags,
        crate::admin::permissions::handler::audits,
        crate::admin::profile::handler::admin_profile,
        crate::admin::profile::handler::update_admin_preferences,
        crate::admin::accounts::handler::create_admin,
        crate::admin::accounts::handler::request_create_admin_code,
        crate::admin::accounts::handler::list_admins,
        crate::admin::accounts::handler::update_admin,
        crate::admin::accounts::handler::set_admin_status,
        crate::admin::publication_permission::update,
        crate::admin::accounts::handler::reset_admin_password,
        crate::admin::accounts::handler::list_users,
        crate::admin::accounts::handler::get_user,
        crate::admin::accounts::handler::set_user_status,
        crate::admin::accounts::handler::update_user,
        // catalog 域
        crate::catalog::taxonomies::list,
        crate::catalog::taxonomies::create,
        crate::catalog::taxonomies::update,
        crate::catalog::taxonomies::remove,
        crate::catalog::form_sharing::get,
        crate::catalog::form_sharing::update,
        crate::catalog::handler::catalog,
        crate::catalog::form_types::list,
        crate::catalog::form_types::create,
        crate::catalog::form_types::update,
        crate::catalog::form_types::remove,
        crate::catalog::handler::list_parts,
        crate::catalog::handler::create_part,
        crate::catalog::handler::update_part,
        crate::catalog::handler::delete_part,
        crate::catalog::handler::list_sub_parts,
        crate::catalog::handler::create_sub_part,
        crate::catalog::handler::update_sub_part,
        crate::catalog::handler::delete_sub_part,
        crate::lexicon_next::entry_states::read,
        crate::lexicon_next::workspace_list,
        crate::lexicon_next::workspace_read,
        crate::lexicon_next::workspace_stats,
        crate::lexicon_next::workspace_creators,
        crate::lexicon_next::workspace_updaters,
        crate::lexicon_next::workspace_annotation,
        crate::lexicon_next::workspace_command,
        crate::lexicon_next::capabilities,
        crate::lexicon_next::studio::read,
        crate::lexicon_next::studio::save,
        crate::lexicon_next::studio::chat,
        crate::lexicon_next::studio::yuque::read_yuque,
        crate::lexicon_next::studio::parts::threads,
        crate::lexicon_next::studio::parts::thread,
        crate::lexicon_next::studio::parts::catalog,
        crate::lexicon_next::studio::parts::changes,
        crate::lexicon_next::studio::usage::estimate,
        crate::lexicon_next::studio::usage::receipt,
        crate::lexicon_next::generation::advance,
        crate::lexicon_next::generation::candidates,
        crate::lexicon_next::generation::example_assistant::ask_example_candidate,
        crate::lexicon_next::generation::form_assistant::ask_form_candidate,
        crate::lexicon_next::generation::dictionary_reference,
        crate::lexicon_next::draft_schema,
        crate::lexicon_next::test_fixtures::create,
        crate::lexicon_next::practice_copy::copy_draft,
        crate::lexicon_next::practice::practice,
        crate::lexicon_next::practice_reviews::command,
        crate::lexicon_next::test_purge::purge,
        crate::lexicon_next::assessment::read,
        crate::lexicon_next::assessment::decide,
        crate::lexicon_next::teaching_reviews::list,
        crate::lexicon_next::teaching_reviews::record,
        crate::lexicon_next::publications::read,
        crate::lexicon_next::publications::preview,
        crate::lexicon_next::publications::publish,
        crate::lexicon_next::review_items::confirm,
        crate::lexicon_next::assistant_tasks::start,
        crate::lexicon_next::assistant_tasks::latest,
        crate::lexicon_next::assistant_tasks::retry,
        crate::lexicon_next::equivalent_catalog,
        crate::lexicon_next::list,
        crate::lexicon_next::create,
        crate::lexicon_next::detect,
        crate::lexicon_next::match_entries,
        crate::lexicon_next::read,
        crate::lexicon_next::inbound_references::read,
        crate::lexicon_next::save,
        crate::lexicon_next::view,
        crate::lexicon_next::sentences::list,
        crate::lexicon_next::sentences::list_by_referencing_entry,
        crate::lexicon_next::sentences::list_by_referencing_entry_id,
        crate::lexicon_next::sentence_referencing_entries::read,
        crate::lexicon_next::sentences::read,
        crate::lexicon_next::sentences::create,
        crate::lexicon_next::sentences::save,
        // lexicon 域
        crate::lexicon::handler::query::list,
        crate::lexicon::handler::query::related_search,
        crate::lexicon::handler::query::stats,
        crate::lexicon::handler::query::creators,
        crate::lexicon::handler::commands::detect,
        crate::lexicon::handler::query::surface_match_snapshot_page,
        crate::lexicon::handler::commands::create,
        crate::lexicon::handler::commands::update_annotation,
        crate::lexicon::handler::lifecycle::archive_batch,
        crate::lexicon::handler::lifecycle::archive_impact,
        crate::lexicon::handler::lifecycle::restore_batch,
        crate::lexicon::handler::query::get,
        crate::lexicon::handler::query::inbound_references,
        crate::lexicon::handler::query::list_publications,
        crate::lexicon::handler::query::get_publication,
        crate::lexicon::handler::lifecycle::archive,
        crate::lexicon::handler::lifecycle::delete_draft,
        crate::lexicon::handler::lifecycle::delete_batch,
        crate::lexicon::handler::lifecycle::restore,
        crate::lexicon::handler::commands::preview_forms_impact,
        crate::lexicon::handler::commands::save_forms,
        crate::lexicon::handler::commands::update_audio,
        crate::lexicon::handler::commands::save_meanings,
        crate::lexicon::handler::commands::validate,
        crate::lexicon::handler::audio_publication::check,
        crate::lexicon::handler::audio_publication::confirm,
        crate::lexicon::handler::audio_publication::check_sentence,
        crate::lexicon::handler::audio_publication::confirm_sentence,
        crate::lexicon::handler::commands::publish,
        crate::lexicon::handler::commands::publish_batch,
        crate::lexicon::handler::commands::rollback_publication,
        crate::lexicon::handler::commands::restore_draft_from_publication,
        crate::lexicon::handler::query::search_component_targets,
        crate::speech::generated::generate,
        crate::speech::dubbing::resolve,
        crate::speech::audio_updates::settings,
        crate::speech::audio_updates::save_settings,
        crate::speech::audio_updates::get_updates,
        crate::speech::audio_updates::all_updates,
        crate::speech::audio_updates::cancel,
        crate::speech::audio_updates::retry,
        crate::lexicon::audio_assets::handler::create_audio_upload,
        crate::lexicon::audio_assets::handler::confirm_audio_asset,
        crate::lexicon::audio_assets::handler::update_audio_asset,
        crate::lexicon::audio_assets::handler::audio_asset_url,
        crate::lexicon::audio_assets::handler::audio_asset_content,
        crate::speech::preview::handler::list_voices,
        crate::speech::preview::handler::create_preview,
        crate::speech::preview::handler::preview_content,
        crate::speech::preview::handler::render_ssml,
        crate::speech::preview::handler::manual_preview,
        crate::speech::library::handler::list,
        crate::speech::library::handler::groups,
        crate::speech::library::handler::save_groups,
        crate::speech::library::handler::create_group,
        crate::speech::library::handler::save_group,
        crate::speech::library::handler::save_order,
        crate::speech::library::handler::delete_group,
        crate::speech::library::handler::save_settings,
        crate::speech::library::handler::save_description,
        crate::speech::library::handler::save_accent,
        crate::speech::library::handler::restore_description,
    ),
    components(
        schemas(
            crate::dictation_batches::model::DictationBatch,
            crate::dictation_batches::model::DictationBatchItem,
            crate::dictation_batches::model::DictationCandidate,
            crate::dictation_batches::model::DictationAccent,
            crate::dictation_batches::model::DictationBatchState,
            crate::dictation_batches::model::CreateDictationBatch,
            crate::dictation_batches::model::ApproveDictationBatch,
            crate::dictation_batches::model::ReviewDictationBatch,
            crate::dictation_batches::model::DictationBulkBatch,
            crate::dictation_batches::model::DictationBulkPlan,
            crate::dictation_batches::model::DictationReviewItem,
            crate::admin::ai_ledger::AiLedgerPage,
            crate::admin::ai_models::AiProbeStatus,
            crate::admin::ai_models::AiProbeState,
            crate::admin::ai_models::AiProbeError,
            crate::admin::ai_models::AiModelProbe,
            crate::admin::ai_models::AiModelProbeReport,
            crate::admin::ai_models::AiModelSource,
            crate::admin::ai_models::AiModelSelection,
            crate::admin::chatgpt::ChatGPTSetup,
            crate::admin::chatgpt::ChatGPTLoginMethod,
            crate::admin::chatgpt::ChatGPTAccount,
            crate::admin::chatgpt::ChatGPTAccounts,
            crate::admin::chatgpt::ChatGPTAccountInput,
            crate::admin::chatgpt::ChatGPTLogin,
            crate::admin::chatgpt::ChatGPTLoginState,
            crate::admin::chatgpt::ChatGPTLoginError,
            crate::admin::chatgpt::ChatGPTLoginStatus,
            crate::admin::chatgpt::ChatGPTLogout,
            crate::admin::ai_ledger::AiCostOverview,
            crate::admin::ai_ledger::AiCostLedgerPage,
            crate::check_ins::CheckInDay,
            crate::learning_tasks::plans::study::StudyTask,
            crate::learning_tasks::plans::study::StudyToday,
            crate::learning_tasks::plans::study::StudyOverview,
            crate::learning_tasks::plans::study::StudyTaskPage,
            crate::learning_tasks::plans::study::StudySource,
            crate::learning_tasks::plans::study::StudyUnit,
            crate::learning_tasks::plans::study::StudyAction,
            crate::learning_tasks::plans::study::StudyFilter,
            crate::learning_tasks::plans::study::StudyView,

            crate::check_ins::CheckInMonth,
            crate::check_ins::CheckInStatus,
            crate::check_ins::CheckInSource,
            crate::check_ins::CheckInTask,
            crate::check_ins::CheckInDetail,
            crate::learning_tasks::dto::LearningTaskState,
            crate::follow_along::dto::FollowAlongEntry,
            crate::follow_along::dto::FollowAlongAvailability,
            crate::recognition::dto::RecognitionPeer,
            crate::recognition::dto::RecognitionExample,
            crate::recognition::dto::RecognitionSource,
            crate::recognition::dto::RecognitionDraft,
            crate::recognition::dto::RecognitionLevel,
            crate::recognition::dto::RecognitionBatch,
            crate::recognition::dto::RecognitionOverview,
            crate::recognition::dto::RecognitionItem,
            crate::recognition::dto::RecognitionPage,
            crate::recognition::dto::RecognitionIndex,
            crate::recognition::dto::RecognitionCreate,
            crate::recognition::dto::RecognitionControl,
            crate::recognition::dto::RecognitionChange,
            crate::recognition::dto::RecognitionAction,
            crate::recognition::dto::RecognitionDecision,
            crate::recognition::dto::RecognitionReview,
            crate::recognition::dto::RecognitionReceipt,
            crate::recognition::dto::FreePracticeOpen,
            crate::recognition::dto::FreePracticeAnswer,
            crate::recognition::dto::FreePracticeAdvance,
            crate::recognition::dto::FreePracticeOption,
            crate::recognition::dto::FreePracticeQuestion,
            crate::recognition::dto::FreePracticeFeedback,
            crate::recognition::dto::FreePracticeList,
            crate::recognition::dto::FreePractice,
            crate::follow_along::dto::FollowAlongLocale,
            crate::follow_along::dto::FollowAlongMeaning,
            crate::follow_along::dto::FollowAlongQuestion,
            crate::follow_along::dto::FollowAlongRunState,
            crate::follow_along::dto::FollowAlongRun,
            crate::follow_along::dto::FollowAlongAudio,
            crate::follow_along::dto::FollowAlongOutcome,
            crate::follow_along::dto::FollowAlongAssessment,
            crate::follow_along::dto::FollowAlongOperation,
            crate::follow_along::dto::FollowAlongAdvance,
            crate::wordlists::dto::WordlistView,
            crate::wordlists::dto::WordlistSort,
            crate::wordlists::dto::WordlistReviewState,
            crate::wordlists::library::dto::LibrarySpace,
            crate::wordlists::custom_audio::dto::AudioGeneration,
            crate::wordlists::custom_audio::dto::AudioState,
            crate::wordlists::custom_audio::dto::AudioStatus,
            crate::wordlists::custom_audio::dto::AudioStatuses,
            crate::avatar::dto::AvatarUploadRequest,
            crate::avatar::dto::AvatarConfirmRequest,
            crate::avatar::dto::AvatarUpload,
            crate::avatar::dto::AvatarUploadResponse,
            crate::avatar::dto::AvatarConfirmResponse,
            crate::teacher_classes::model::TeacherClass,
            crate::teacher_classes::model::JoinInfo,
            crate::teacher_classes::model::ClassRequest,
            crate::teacher_classes::model::ClassProgress,
            crate::teacher_classes::model::ClassMember,
            crate::teacher_classes::model::ClassSource,
            crate::teacher_classes::model::ClassUnit,
            crate::teacher_classes::model::ClassStudyList,
            crate::teacher_classes::model::ClassStudy,
            crate::teacher_classes::model::ClassTarget,
            crate::teacher_classes::model::ClassTask,
            crate::teacher_classes::model::ClassTaskDetail,
            crate::teacher_classes::remedies::ClassRemedy,
            crate::teacher_classes::model::TaskDraft,
            crate::teacher_classes::model::EndClassTask,
            crate::teacher_classes::model::ClassTypeReport,
            crate::teacher_classes::model::AssignmentReport,
            crate::teacher_classes::model::MemberAssignmentReport,
            crate::teacher_classes::model::TaskDraftV2,
            crate::teacher_classes::model::AssignmentDraft,
            crate::teacher_classes::model::ClassQuestionType,
            crate::teacher_classes::model::ClassTaskQuestionTypes,
            crate::teacher_classes::model::TaskPreviewV2,
            crate::teacher_classes::model::TaskPreviewMembersInput,
            crate::teacher_classes::model::TaskPreviewMembers,
            crate::teacher_classes::model::AssignmentCapabilities,
            crate::teacher_classes::model::ClassTaskQuestionTypesV2,
            crate::teacher_classes::model::PublicationRequest,
            crate::teacher_classes::model::PublishTaskV2,
            crate::teacher_classes::model::AssignmentPreviewRequest,
            crate::teacher_classes::model::AssignmentPreviewResponse,
            crate::teacher_classes::model::TaskPreview,
            crate::teacher_classes::model::SourcePreview,
            crate::teacher_classes::model::SourceEdit,
            crate::teacher_classes::model::ClassSources,
            crate::teacher_classes::model::ClassWork,
            crate::teacher_classes::model::ClassExercise,
            crate::teacher_classes::model::ClassAnswer,
            crate::teacher_classes::model::ClassTurn,
            crate::teacher_classes::model::ClassResponse,
            crate::teacher_classes::model::JoinList,
            crate::teacher_classes::model::StudentClasses,
            crate::teacher_classes::model::StudentClass,
            crate::teacher_classes::model::StudentClassTasks,
            crate::teacher_classes::model::StudentClassTask,
            crate::teacher_classes::model::StudentClassSources,
            crate::teacher_classes::model::StudentClassReading,
            crate::teacher_classes::model::StudentClassMembers,
            crate::teacher_classes::model::LeaveStudentClass,
            crate::teacher_classes::model::StudentClassSource,
            crate::teacher_classes::model::StudentClassUnit,
            crate::teacher_classes::model::StudentClassMember,
            crate::teacher_classes::model::ClassRequests,
            crate::teacher_classes::model::ClassMembers,
            crate::teacher_classes::model::ClassTasks,
            crate::teacher_classes::model::ClassWorks,
            crate::teacher_classes::model::ClassCodeInput,
            crate::teacher_classes::model::ClassDecision,
            crate::teacher_classes::model::ConfirmSources,
            crate::teacher_classes::model::PublishTask,

            crate::teacher_classes::model::TeacherClassList,
            crate::teacher_classes::model::ClassWordlistQuery,
            crate::teacher_classes::model::ClassNameKind,
            crate::teacher_classes::model::ClassNameSuggestions,
            crate::teacher_classes::model::CreateTeacherClass,
            crate::teacher_classes::model::UpdateClassCampus,
            crate::teacher_certification::model::TeacherApplication,
            crate::teacher_certification::model::TeacherCertification,
            crate::teacher_certification::model::TeacherApplicationDetail,
            crate::teacher_certification::model::TeacherApplicationList,
            crate::teacher_certification::model::SubmitApplication,
            crate::teacher_certification::model::ReviewDecision,
            crate::teacher_certification::model::ReviewApplication,
            crate::teacher_certification::model::RevokeCertification,
            crate::teacher_certification::model::UserNotification,
            crate::teacher_certification::model::NotificationList,
            crate::teacher_certification::model::ReadAllNotifications,
            crate::teacher_certification::model::ReadNotificationsResult,
            crate::teacher_certification::files::CertificationFile,
            crate::error::ErrorCode,
            crate::error::ProblemDetails,
            crate::error::ProblemMeta,
            crate::error::ProblemReferenceLocation,
            // auth
            crate::auth::handler::UserProfile,
            crate::auth::handler::LoginRequest,
            crate::auth::handler::LoginResponse,
            crate::auth::handler::LoginOtpRequest,
            crate::auth::handler::RegisterRequest,
            crate::auth::handler::Token,
            crate::auth::handler::RefreshResponse,
            crate::auth::handler::AccountDeletionCodeRequest,
            crate::auth::handler::ConfirmAccountDeletionRequest,
            crate::auth::security::ContactChannel,
            crate::auth::security::ContactOperation,
            crate::auth::security::ContactVerificationCodeRequest,
            crate::auth::security::ContactBindCodeRequest,
            crate::auth::security::ContactBindRequest,
            crate::auth::security::ContactUnbindRequest,
            crate::auth::security::PasswordForgotRequest,
            crate::auth::security::PasswordResetRequest,
            crate::auth::security::PasswordChangeRequest,
            crate::auth::security::PasswordStatus,
            // user
            crate::user::handler::MeResponse,
            crate::i18n::InterfaceLocaleV1,
            crate::i18n::InterfaceSurface,
            crate::i18n::InterfaceCapabilities,
            crate::user::preferences::UserInterfacePreferences,
            crate::user::preferences::UserInterfacePreferencesResponse,
            crate::user::preferences::UpdateUserInterfacePreferences,
            crate::user::handler::LearningSettingsResponse,
            crate::user::handler::PromoteLevel,
            crate::user::handler::PromotionTarget,
            crate::learning_tasks::plans::starter::StarterCourse,
            crate::learning_tasks::plans::starter::StarterGroup,
            crate::learning_tasks::plans::starter::StarterWord,
            crate::learning_tasks::plans::starter::StartStarter,
            crate::learning_tasks::plans::starter::StarterPlan,
            crate::user::handler::UpdateLearningVariant,
            crate::user::model::LearningSettings,
            crate::user::model::CefrLevel,
            crate::user::model::EnglishVariant,
            crate::user::handler::UpdateProfileRequest,
            crate::user::handler::UpdateProfileResponse,
            crate::user::model::UserRole,
            crate::user::model::AccountDeletionChannel,
            // otp
            crate::otp::handler::SendOtpRequest,
            crate::otp::model::Purpose,
            // admin
            crate::admin::auth::handler::AdminLoginRequest,
            crate::admin::auth::handler::AdminLoginResponse,
            crate::admin::auth::handler::AdminRefreshResponse,
            crate::admin::auth::handler::AdminLoginOtpRequest,
            crate::admin::auth::handler::ChangePasswordRequest,
            crate::admin::auth::handler::AdminProfile,
            crate::admin::profile::handler::AdminProfileResponse,
            crate::admin::profile::handler::AdminPreferences,
            crate::admin::AdminLexiconLanguages,
            crate::admin::profile::handler::UpdateAdminPreferencesRequest,
            crate::admin::profile::handler::UpdateAdminPreferencesResponse,
            crate::admin::auth::handler::AdminToken,
            crate::admin::AdminRole,
            crate::admin::AdminStatus,
            crate::admin::AdminDialectPreference,
            crate::admin::accounts::AdminAccountAdminResponse,
            crate::admin::accounts::AdminCreatorResponse,
            crate::admin::accounts::AdminAccountUserResponse,
            crate::admin::accounts::AdminUserListResponse,
            crate::api::PaginationMeta,
            crate::api::PaginatedResponse<crate::admin::accounts::AdminAccountAdminResponse>,
            crate::admin::accounts::handler::CreateAdminRequest,
            crate::admin::accounts::handler::UpdateAdminRequest,
            crate::admin::accounts::handler::CreateAdminResponse,
            crate::admin::accounts::handler::UpdateAdminStatusRequest,
            crate::admin::accounts::handler::ResetAdminPasswordResponse,
            crate::admin::accounts::handler::UpdateUserStatusRequest,
            crate::admin::accounts::handler::UpdateUserRequest,
            crate::user::model::UserStatus,
            // dashboard
            crate::dashboard::dto::AdminDashboardOverview,
            crate::dashboard::dto::DashboardUsers,
            crate::dashboard::dto::DashboardTasks,
            crate::dashboard::dto::DashboardLexicon,
            crate::dashboard::dto::DashboardCoins,
            crate::dashboard::dto::DashboardDailyPoint,
            crate::dashboard::dto::DashboardWeeklyPoint,
            crate::dashboard::dto::DashboardCoinFlowPoint,
            crate::dashboard::dto::DashboardLearningProgress,
            // catalog
            crate::catalog::taxonomies::model::LexiconTaxonomy,
            crate::catalog::taxonomies::model::LexiconTaxonomyKind,
            crate::catalog::taxonomies::model::CreateTaxonomyRequest,
            crate::catalog::taxonomies::model::UpdateTaxonomyRequest,
            crate::api::PaginatedResponse<crate::catalog::taxonomies::model::LexiconTaxonomy>,
            crate::catalog::model::Actor,
            crate::catalog::model::CatalogResponse,
            crate::catalog::model::CatalogPart,
            crate::catalog::model::CatalogSubPart,
            crate::catalog::model::PartOfSpeechConfig,
            crate::catalog::model::SubPartOfSpeechConfig,
            crate::catalog::model::SubPartListResponse,
            crate::catalog::model::CreatePartRequest,
            crate::catalog::model::UpdatePartRequest,
            crate::catalog::model::CreateSubPartRequest,
            crate::catalog::model::UpdateSubPartRequest,
            crate::api::PaginatedResponse<crate::catalog::model::PartOfSpeechConfig>,
            // lexicon
            crate::lexicon::dto::EntryKind,
            crate::lexicon::dto::Dialect,
            crate::lexicon::dto::SourceDialect,
            crate::lexicon::dto::TextOrigin,
            crate::lexicon::dto::WordHeadwordsV2,
            crate::lexicon::dto::SurfaceMatchCandidateV2,
            crate::lexicon::dto::ExistingSurfaceSourceV2,
            crate::lexicon::dto::SurfaceContentScopeV2,
            crate::lexicon::dto::SurfaceConfirmationReasonV2,
            crate::lexicon::dto::SurfaceMatchCategoryV2,
            crate::lexicon::dto::SurfaceAttentionLevelV2,
            crate::lexicon::dto::SurfaceMatchSeverityV2,
            crate::lexicon::dto::ExistingSurfaceMatchV2,
            crate::lexicon::dto::RelationTypeV2,
            crate::lexicon::dto::RelationReferenceCountsV2,
            crate::lexicon::dto::RelationReferencePreviewV2,
            crate::lexicon::dto::RelationReferenceSummaryV2,
            crate::lexicon::dto::SurfacePolicyNameV2,
            crate::lexicon::dto::SurfacePolicyBlockCodeV2,
            crate::lexicon::dto::RichTextSpan,
            crate::lexicon::dto::RichTextSpanKind,
            crate::lexicon::dto::RichTextEmphasisLevel,
            crate::lexicon::dto::RichTextPhonemeAlphabet,
            crate::lexicon::dto::RichTextHighlightColor,
            crate::lexicon::dto::RichTextAnnotation,
            crate::lexicon::dto::LiaisonBowl,
            crate::lexicon::dto::RichTextV1,
            crate::lexicon::dto::RichTextV2,
            crate::lexicon::dto::PersistedWordStep,
            crate::lexicon::dto::WordCreationStep,
            crate::lexicon::dto::AdminWordStatus,
            crate::lexicon::dto::AdminWordListPage,
            crate::lexicon::dto::AdminWordListResponse,
            crate::lexicon::dto::RelatedSearchMatchMode,
            crate::lexicon::dto::RelatedSearchLegacyResponse,
            crate::lexicon::dto::RelatedSearchV2Response,
            crate::lexicon::dto::RelatedSearchResponse,
            crate::lexicon::dto::AdminWordStats,
            crate::lexicon::dto::AdminWordCreator,
            crate::lexicon::dto::StepSaveIntent,
            crate::lexicon::dto::V3DraftValidationIssue,
            crate::lexicon::dto::DraftReferenceLocation,
            crate::lexicon::dto::DraftNodeLocation,
            crate::lexicon::dto::DeleteDraftInput,
            crate::lexicon::dto::EntryLifecycleInput,
            crate::lexicon::dto::EntryRestoreInput,
            crate::lexicon::dto::EntryRestoreBatchInput,
            crate::lexicon::dto::EntryRestoreState,
            crate::lexicon::dto::EntryLifecycleTarget,
            crate::lexicon::dto::EntryLifecycleBatchInput,
            crate::lexicon::dto::EntryDeleteBatchInput,
            crate::lexicon::dto::EntryReferenceKind,
            crate::lexicon::dto::EntryReferencePreview,
            crate::lexicon::dto::EntryReferenceSummary,
            crate::lexicon::dto::EntryDeleteBatchResponse,
            crate::lexicon::dto::EntryLifecycleBatchResponse,
            // Smart Lexicon V3 Phase 1 contract (storage remains capability-gated)
            crate::lexicon::dto::EnglishLanguageV3,
            crate::lexicon::dto::WordEntryKindV3,
            crate::lexicon::dto::WordFormTypeV3,
            crate::lexicon::dto::CommonDialectV3,
            crate::lexicon::dto::UkDialectV3,
            crate::lexicon::dto::UsDialectV3,
            crate::lexicon::dto::WordPronunciationV3,
            crate::lexicon::dto::PronunciationSynthesisV3,
            crate::lexicon::dto::PronunciationSynthesisCandidateV3,
            crate::lexicon::dto::SpellingSpeechV3,
            crate::lexicon::dto::SynthesisSpeechV3,
            crate::lexicon::dto::WordCommonFormVariantV3,
            crate::lexicon::dto::WordUkFormVariantV3,
            crate::lexicon::dto::WordUsFormVariantV3,
            crate::lexicon::dto::WordRegionalVariantsV3,
            crate::lexicon::dto::WordConcreteFormV3,
            crate::lexicon::dto::WordFormGroupMemberV3,
            crate::lexicon::dto::WordFormGroupV3,
            crate::lexicon::dto::FormGroupScopeV3,
            crate::lexicon::dto::DialectModeV3,
            crate::lexicon::dto::DialectRulesV3,
            crate::lexicon::dto::WordPosFormsV3,
            crate::lexicon::dto::FormsStepRepresentationV3,
            crate::lexicon::dto::RichTextSpanV3,
            crate::lexicon::dto::RichTextAnnotationV3,
            crate::lexicon::dto::RichTextV1V3,
            crate::lexicon::dto::RichTextV2V3,
            crate::lexicon::dto::RichTextV3,
            crate::lexicon::dto::RichTextVariantV3,
            crate::lexicon::dto::VoiceProfileV3,
            crate::lexicon::dto::DialectVariantRichTextSlotV3,
            crate::lexicon::dto::EnglishTextV3,
            crate::lexicon::dto::GrammarFormLinkV3,
            crate::lexicon::dto::GrammarVariantV3,
            crate::lexicon::dto::GrammarStructureV3,
            crate::lexicon::dto::WordDefinitionV3,
            crate::lexicon::dto::WordSentenceLinkV3,
            crate::lexicon::dto::WordSentenceAssociationV3,
            crate::lexicon::dto::SentenceTargetMatchKindV3,
            crate::lexicon::dto::SentenceTargetMatchEvidenceV3,
            crate::lexicon::dto::SentenceTargetSenseV3,
            crate::lexicon::dto::SentenceTargetCandidateFormV3,
            crate::lexicon::dto::PublishedSentenceTargetCandidateV3,
            crate::lexicon::dto::SearchComponentTargetsV3Input,
            crate::lexicon::dto::ComponentTargetMatchV3,
            crate::lexicon::dto::SearchComponentTargetsV3Response,
            crate::lexicon::dto::WordSentenceV3,
            crate::lexicon::dto::WordRelationV3,
            crate::lexicon::dto::WordSenseV3,
            crate::lexicon::dto::SenseGroupV3,
            crate::lexicon::dto::WordPosMeaningsV3,
            crate::lexicon::dto::DraftMeaningsStepContentV3,
            crate::lexicon::dto::WordSentenceWritableV3,
            crate::lexicon::dto::WordRelationWritableV3,
            crate::lexicon::dto::WordSenseWritableV3,
            crate::lexicon::dto::WordPosMeaningsWritableV3,
            crate::lexicon::dto::DraftMeaningsStepContentWritableV3,
            crate::lexicon::dto::EntryPresentationV3,
            crate::lexicon::dto::V3PublicationCapability,
            crate::lexicon::dto::PronunciationNormalizationVersionV3,
            crate::lexicon::dto::AdminWordV3Capabilities,
            crate::lexicon::dto::AdminWordV3,
            crate::lexicon::dto::AdminWordV3Envelope,
            crate::lexicon::dto::AdminWordDraftV3Envelope,
            crate::lexicon::dto::V3RetiredNodeRole,
            crate::lexicon::dto::RetiredStableNodeV3,
            crate::lexicon::dto::CreateAdminWordV3Input,
            crate::lexicon::dto::PreviewFormsImpactInputV3,
            crate::lexicon::dto::SaveFormsStepInputV3,
            crate::lexicon::dto::SaveMeaningsStepInputV3,
            crate::lexicon::dto::ValidateAdminWordV3Input,
            crate::lexicon::dto::PublishAdminWordV3Input,
            crate::lexicon::dto::RollbackPublicationV3Input,
            crate::lexicon::dto::RestoreDraftFromPublicationV3Input,
            crate::lexicon::dto::FormsImpactResponseV3,
            crate::lexicon::dto::FormsImpactNodeTypeV3,
            crate::lexicon::dto::FormsImpactItemV3,
            crate::lexicon::dto::InboundReferencesV3,
            crate::lexicon::dto::InboundReferenceV3,
            crate::lexicon::dto::InboundReferenceKindV3,
            crate::lexicon::dto::InboundReferenceNodeTypeV3,
            crate::lexicon::dto::InboundReferenceNodeV3,
            crate::lexicon::dto::InboundReferenceTargetV3,
            crate::lexicon::dto::InboundReferenceSourceV3,
            crate::lexicon::dto::V3ValidationIssueCode,
            crate::lexicon::dto::V3DraftNodeLocation,
            crate::lexicon::dto::DraftValidationResponseV3,
            crate::lexicon::handler::audio_publication::CheckPublicationAudio,
            crate::lexicon::handler::audio_publication::ConfirmPublicationAudio,
            crate::lexicon::handler::audio_publication::PublicationAudioReview,
            crate::lexicon::dto::FormSurfaceMatchV3,
            crate::lexicon::dto::SurfaceMatchItemV3,
            crate::lexicon::dto::RelationReferencePreviewV3,
            crate::lexicon::dto::RelationReferenceSummaryV3,
            crate::lexicon::dto::MatchedEntryContextV3,
            crate::lexicon::dto::SurfaceMatchPageBaseV3,
            crate::lexicon::dto::SurfaceMatchEnabledNextPageV3,
            crate::lexicon::dto::SurfaceMatchEnabledTerminalPageV3,
            crate::lexicon::dto::SurfaceMatchTemporarilyDisabledPageV3,
            crate::lexicon::dto::SurfaceMatchPageV3,
            crate::lexicon::dto::DetectLexiconSurfaceV3Input,
            crate::lexicon::dto::DetectionSurfaceRequestEchoV3,
            crate::lexicon::dto::DictionaryProviderEvidenceV3,
            crate::lexicon::dto::DictionaryCoverageV3,
            crate::lexicon::dto::DictionaryProvenanceV3,
            crate::lexicon::dto::DictionaryPronunciationEvidenceV3,
            crate::lexicon::dto::SuggestedCommonFormVariantV3,
            crate::lexicon::dto::SuggestedUkFormVariantV3,
            crate::lexicon::dto::SuggestedUsFormVariantV3,
            crate::lexicon::dto::SuggestedRegionalVariantsV3,
            crate::lexicon::dto::SuggestedConcreteFormV3,
            crate::lexicon::dto::BuiltinDictionaryEvidenceV3,
            crate::lexicon::dto::DetectLexiconSurfaceResponseV3,
            crate::lexicon::dto::AdminWordPublicationV3,
            crate::lexicon::dto::AdminWordPublicationEnvelope,
            crate::lexicon::dto::AdminWordPublicationListResponse,
            crate::lexicon::dto::AdminWordListItemV3,
            crate::lexicon::dto::EntryNameVariantV3,
            crate::lexicon::dto::RelatedWordMatchV3,
            crate::lexicon::dto::RelatedWordSenseV3,
            crate::lexicon::dto::RelatedWordResultV3,
            crate::lexicon::audio_assets::dto::AudioAssetLocale,
            crate::lexicon::audio_assets::dto::AudioAssetGender,
            crate::lexicon::audio_assets::dto::CreateAudioUploadRequest,
            crate::lexicon::audio_assets::dto::AudioUploadTicket,
            crate::lexicon::audio_assets::dto::CreateAudioUploadResponse,
            crate::lexicon::audio_assets::dto::ConfirmAudioAssetRequest,
            crate::lexicon::audio_assets::dto::UpdateAudioAssetRequest,
            crate::lexicon::audio_assets::dto::AudioAsset,
            crate::lexicon::audio_assets::dto::ConfirmAudioAssetResponse,
            crate::lexicon::audio_assets::dto::AudioAssetUrlResponse,
            crate::speech::preview::dto::CreatePreviewRequest,
            crate::speech::preview::dto::VoiceCapabilities,
            crate::speech::VoiceMetadata,
            crate::speech::preview::dto::VoiceResponse,
            crate::speech::preview::dto::VoiceListResponse,
            crate::speech::preview::dto::PreviewCacheStatus,
            crate::speech::preview::dto::PreviewResponse,
            crate::speech::library::dto::DubbingRecommendation,
            crate::speech::library::dto::DubbingGroup,
            crate::speech::library::dto::DubbingGroupsResponse,
            crate::speech::library::dto::SaveDubbingGroupsRequest,
            crate::speech::library::dto::SaveDubbingGroupOrderRequest,
            crate::speech::library::dto::VoiceParameters,
            crate::speech::library::dto::VoiceLibraryItem,
            crate::speech::library::dto::VoiceLibraryResponse,
            crate::speech::library::dto::SaveVoiceSettingsRequest,
            crate::speech::library::dto::SaveVoiceDescriptionRequest,
        )
    ),
    tags(
        (name = "auth", description = "认证 / 会话"),
        (name = "user", description = "用户"),
        (name = "otp", description = "验证码"),
        (name = "admin", description = "管理后台认证 / 会话"),
        (name = "admin-accounts", description = "管理后台管理员账号治理"),
        (name = "admin-users", description = "管理后台 C 端用户管理"),
        (name = "admin-dashboard", description = "管理后台首页数据看板"),
        (name = "admin-catalog", description = "管理后台词性目录配置"),
        (name = "admin-lexicon", description = "管理后台智能词库创编与发布"),
        (name = "admin-speech", description = "管理后台语音目录与试听"),
    )
)]
pub(crate) struct InternalApiDoc;

pub struct ApiDoc;
impl OpenApi for ApiDoc {
    fn openapi() -> utoipa::openapi::OpenApi {
        let mut document = InternalApiDoc::openapi();
        crate::api::meaning::PublicContract.modify(&mut document);
        document
    }
}

// A strict LearningRun in allOf would reject the optional sibling field.
struct StartResponseSchemaAddon;
impl Modify for StartResponseSchemaAddon {
    fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
        let components = openapi.components.as_mut().expect("derived components");
        let name = "StartLearningRunResponse";
        let mut base = component_schema_json(components, "LearningRun");
        let generated = component_schema_json(components, name);
        let page = &generated["allOf"][1]["properties"]["initial_questions"];
        assert!(page.is_object());
        base["properties"]["initial_questions"] = page.clone();
        components.schemas.insert(
            name.into(),
            serde_json::from_value(base).expect("flattened learning run"),
        );
    }
}

// Serde flattens the strict draft. In an allOf, additionalProperties=false on
// the draft alone would reject the sibling mode / publication confirmation.
struct AssignmentSchemaAddon;
impl Modify for AssignmentSchemaAddon {
    fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
        let components = openapi.components.as_mut().expect("derived components");
        for name in ["TaskDraftV2", "PublishTaskV2"] {
            let mut generated = component_schema_json(components, name);
            let mut base = generated["allOf"][0].take();
            let extra = &generated["allOf"][1];
            base["properties"]
                .as_object_mut()
                .expect("draft properties")
                .extend(
                    extra["properties"]
                        .as_object()
                        .expect("confirmation properties")
                        .clone(),
                );
            base["required"]
                .as_array_mut()
                .expect("draft fields")
                .extend(
                    extra["required"]
                        .as_array()
                        .expect("confirmation fields")
                        .clone(),
                );
            components.schemas.insert(
                name.to_owned(),
                serde_json::from_value(base).expect("flattened assignment"),
            );
        }
    }
}

/// Utoipa can emit strict enum branches as open objects. Close the affected
/// wire unions so OpenAPI matches Serde validation.
struct DetectionSnapshotSchemaAddon;

impl Modify for DetectionSnapshotSchemaAddon {
    fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
        let components = openapi
            .components
            .as_mut()
            .expect("derived OpenAPI must contain components");
        for name in [
            "SurfaceMatchCandidateV2",
            "ExistingSurfaceSourceV2",
            "SurfaceMatchItemV3",
            "SubmitLearningAnswer",
        ] {
            let mut tagged_union = component_schema_json(components, name);
            for branch in tagged_union["oneOf"]
                .as_array_mut()
                .unwrap_or_else(|| panic!("schema {name} must contain oneOf branches"))
            {
                branch["additionalProperties"] = serde_json::json!(false);
            }
            components.schemas.insert(
                name.to_owned(),
                serde_json::from_value(tagged_union)
                    .unwrap_or_else(|_| panic!("closed schema {name} must deserialize")),
            );
        }
    }
}

fn complete_surface_page_branch(
    base: &serde_json::Value,
    extension: &serde_json::Value,
) -> serde_json::Value {
    let mut complete = base.clone();
    complete["additionalProperties"] = serde_json::json!(false);
    complete["properties"]
        .as_object_mut()
        .expect("surface page base properties must be an object")
        .extend(
            extension["properties"]
                .as_object()
                .expect("surface page extension properties must be an object")
                .clone(),
        );
    let required = complete["required"]
        .as_array_mut()
        .expect("surface page base required fields must be an array");
    for field in extension["required"]
        .as_array()
        .expect("surface page extension required fields must be an array")
    {
        if !required.contains(field) {
            required.push(field.clone());
        }
    }
    complete
}

fn component_schema_json(
    components: &utoipa::openapi::schema::Components,
    name: &str,
) -> serde_json::Value {
    serde_json::to_value(
        components
            .schemas
            .get(name)
            .unwrap_or_else(|| panic!("schema {name} must be registered")),
    )
    .expect("component schema must serialize")
}

/// Utoipa emits internally tagged enum branches as open objects. Close the V3
/// tagged unions so the generated contract matches serde's `deny_unknown_fields`.
struct SmartLexiconV3SchemaAddon;

impl Modify for SmartLexiconV3SchemaAddon {
    fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
        let components = openapi
            .components
            .as_mut()
            .expect("derived OpenAPI must contain components");
        for (name, discriminator) in [
            ("WordHeadwordsV2", "mode"),
            ("WordRegionalVariantsV3", "mode"),
            ("FormContentRegionalVariantsV3", "mode"),
            ("FormRegionalBindingsV3", "mode"),
            ("V3PublicationCapability", "mode"),
            ("DialectVariantRichTextSlotV3", "state"),
            ("EnglishTextV3", "mode"),
            ("WordDefinitionV3", "definition_mode"),
            ("RichTextAnnotationV3", "type"),
            ("SuggestedRegionalVariantsV3", "mode"),
            ("BuiltinDictionaryEvidenceV3", "status"),
            ("PhraseComponentUsageV3", "state"),
            ("WordSentenceAssociationV3", "state"),
        ] {
            let mut union = component_schema_json(components, name);
            for branch in union["oneOf"]
                .as_array_mut()
                .unwrap_or_else(|| panic!("schema {name} must contain oneOf branches"))
            {
                branch["additionalProperties"] = serde_json::json!(false);
            }
            union["discriminator"] = serde_json::json!({"propertyName": discriminator});
            components.schemas.insert(
                name.to_owned(),
                serde_json::from_value(union)
                    .unwrap_or_else(|_| panic!("closed schema {name} must deserialize")),
            );
        }

        // These response/error containers are shared names, but are server-owned typed
        // objects. Closing them is required for the V3 reachable graph and cannot reject a
        // legacy request because none of them is accepted as request input.
        for name in [
            "AdminWordListPage",
            "ProblemDetails",
            "ProblemMeta",
            "ProblemReferenceLocation",
            "DraftNodeLocation",
            "DraftReferenceLocation",
        ] {
            let mut schema = component_schema_json(components, name);
            schema["additionalProperties"] = serde_json::json!(false);
            components.schemas.insert(
                name.to_owned(),
                serde_json::from_value(schema)
                    .unwrap_or_else(|_| panic!("closed schema {name} must deserialize")),
            );
        }

        let build_relation_union = |name: &str, branch_specs: Vec<(Vec<&str>, Vec<&str>)>| {
            let derived = component_schema_json(components, name);
            let derived_properties = derived["properties"]
                .as_object()
                .expect("relation schema properties must be an object");
            let one_of = branch_specs
                .into_iter()
                .map(|(allowed, required)| {
                    let mut properties = serde_json::Map::new();
                    for field in ["id", "relation", "score"].into_iter().chain(allowed) {
                        properties.insert(field.to_owned(), derived_properties[field].clone());
                    }
                    let required = ["id", "relation", "score"]
                        .into_iter()
                        .chain(required)
                        .collect::<Vec<_>>();
                    serde_json::json!({
                        "type": "object",
                        "additionalProperties": false,
                        "required": required,
                        "properties": properties
                    })
                })
                .collect::<Vec<_>>();
            serde_json::json!({"oneOf": one_of})
        };
        let relation_response = build_relation_union(
            "WordRelationV3",
            vec![
                (
                    vec![
                        "target_word_id",
                        "target_sense_id",
                        "target_headword",
                        "target_gloss",
                        "target_status",
                    ],
                    vec![
                        "target_word_id",
                        "target_sense_id",
                        "target_headword",
                        "target_gloss",
                    ],
                ),
                (
                    vec!["pending_target_headword", "pending_target_gloss"],
                    vec!["pending_target_headword"],
                ),
            ],
        );
        let relation_writable = build_relation_union(
            "WordRelationWritableV3",
            vec![
                (
                    vec!["target_word_id", "target_sense_id"],
                    vec!["target_word_id", "target_sense_id"],
                ),
                (
                    vec!["pending_target_headword", "pending_target_gloss"],
                    vec!["pending_target_headword"],
                ),
            ],
        );
        for (name, schema) in [
            ("WordRelationV3", relation_response),
            ("WordRelationWritableV3", relation_writable),
        ] {
            components.schemas.insert(
                name.to_owned(),
                serde_json::from_value(schema)
                    .unwrap_or_else(|_| panic!("strict schema {name} must deserialize")),
            );
        }
        let page_base = component_schema_json(components, "SurfaceMatchPageBaseV3");
        let mut complete_pages = Vec::new();
        for name in [
            "SurfaceMatchEnabledNextPageV3",
            "SurfaceMatchEnabledTerminalPageV3",
            "SurfaceMatchTemporarilyDisabledPageV3",
        ] {
            let flattened = component_schema_json(components, name);
            let extension = flattened["allOf"]
                .as_array()
                .and_then(|items| items.iter().find(|item| item["properties"].is_object()))
                .cloned()
                .expect("flattened V3 surface page must contain variant fields");
            let complete = complete_surface_page_branch(&page_base, &extension);
            components.schemas.insert(
                name.to_owned(),
                serde_json::from_value(complete.clone())
                    .expect("closed V3 surface page branch must deserialize"),
            );
            complete_pages.push(complete);
        }
        components.schemas.insert(
            "SurfaceMatchPageV3".to_owned(),
            serde_json::from_value::<RefOr<Schema>>(serde_json::json!({
                "oneOf": complete_pages
            }))
            .expect("complete V3 surface page union must deserialize"),
        );
    }
}

/// 注入 Bearer JWT 安全方案，让 Swagger UI 出现 "Authorize" 按钮。
/// 接口上用 `security(("bearer_auth" = []))` 引用这个名字。
pub(crate) struct SecurityAddon;

impl Modify for SecurityAddon {
    fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
        // components 一定存在（derive 已建好），直接取用
        if let Some(components) = openapi.components.as_mut() {
            components.add_security_scheme(
                "bearer_auth",
                SecurityScheme::Http(
                    HttpBuilder::new()
                        .scheme(HttpAuthScheme::Bearer)
                        .bearer_format("JWT")
                        .build(),
                ),
            );
        }
    }
}

/// 补齐 OpenAPI 3.1 必需的响应描述，并给已声明的 4xx/5xx 挂上统一 ProblemDetails。
pub(crate) struct ProblemDetailsAddon;

impl Modify for ProblemDetailsAddon {
    fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
        for path in openapi.paths.paths.values_mut() {
            add_error_response_schema(path.get.as_mut());
            add_error_response_schema(path.put.as_mut());
            add_error_response_schema(path.post.as_mut());
            add_error_response_schema(path.delete.as_mut());
            add_error_response_schema(path.options.as_mut());
            add_error_response_schema(path.head.as_mut());
            add_error_response_schema(path.patch.as_mut());
            add_error_response_schema(path.trace.as_mut());
        }
    }
}

fn add_error_response_schema(operation: Option<&mut Operation>) {
    let Some(operation) = operation else {
        return;
    };
    for (status, response) in &mut operation.responses.responses {
        let RefOr::T(response) = response else {
            continue;
        };
        if response.description.is_empty() {
            response.description = status
                .parse::<http::StatusCode>()
                .ok()
                .and_then(|status| status.canonical_reason())
                .unwrap_or("Response")
                .to_owned();
        }
        let is_error = status
            .parse::<u16>()
            .is_ok_and(|status| (400..600).contains(&status));
        if is_error && response.content.is_empty() {
            response.content.insert(
                "application/problem+json".to_owned(),
                Content::new(Some(Ref::from_schema_name("ProblemDetails"))).into(),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_ref_aware_strict_graph(
        schemas: &serde_json::Map<String, serde_json::Value>,
        root: &str,
    ) {
        fn walk(
            schema: &serde_json::Value,
            schemas: &serde_json::Map<String, serde_json::Value>,
            path: &str,
            visited_refs: &mut std::collections::HashSet<String>,
        ) {
            if let Some(reference) = schema.get("$ref").and_then(serde_json::Value::as_str) {
                let name = reference
                    .strip_prefix("#/components/schemas/")
                    .unwrap_or_else(|| panic!("{path} contains unsupported ref {reference}"));
                if visited_refs.insert(name.to_owned()) {
                    let target = schemas
                        .get(name)
                        .unwrap_or_else(|| panic!("{path} references missing schema {name}"));
                    walk(target, schemas, &format!("{path} -> {name}"), visited_refs);
                }
                return;
            }

            let is_object = schema.get("type").and_then(serde_json::Value::as_str)
                == Some("object")
                || schema
                    .get("properties")
                    .is_some_and(serde_json::Value::is_object);
            if is_object {
                assert_eq!(
                    schema.get("additionalProperties"),
                    Some(&serde_json::Value::Bool(false)),
                    "V3 reachable object must fail closed at {path}"
                );
            }

            if let Some(properties) = schema
                .get("properties")
                .and_then(serde_json::Value::as_object)
            {
                for (name, property) in properties {
                    // Opaque legacy provenance is server-preserved and checked on save;
                    // only this read-only field retains the original unknown keys.
                    if name == "legacy_dubbing"
                        && path.rsplit(" -> ").next() == Some("VoiceProfileV3")
                    {
                        assert_eq!(property["type"], "object");
                        assert_eq!(property["readOnly"], true);
                        assert_eq!(property["additionalProperties"], true);
                        continue;
                    }
                    walk(
                        property,
                        schemas,
                        &format!("{path}.properties.{name}"),
                        visited_refs,
                    );
                }
            }
            for keyword in ["oneOf", "allOf", "anyOf"] {
                if let Some(branches) = schema.get(keyword).and_then(serde_json::Value::as_array) {
                    for (index, branch) in branches.iter().enumerate() {
                        walk(
                            branch,
                            schemas,
                            &format!("{path}.{keyword}[{index}]"),
                            visited_refs,
                        );
                    }
                }
            }
            if let Some(items) = schema.get("items") {
                walk(items, schemas, &format!("{path}.items"), visited_refs);
            }
            if let Some(additional) = schema
                .get("additionalProperties")
                .filter(|value| value.is_object())
            {
                walk(
                    additional,
                    schemas,
                    &format!("{path}.additionalProperties"),
                    visited_refs,
                );
            }
        }

        let mut visited_refs = std::collections::HashSet::new();
        let schema = schemas
            .get(root)
            .unwrap_or_else(|| panic!("missing strict graph root {root}"));
        visited_refs.insert(root.to_owned());
        walk(schema, schemas, root, &mut visited_refs);
    }

    #[test]
    fn meaning_contract_is_consistent_across_readers_and_editors() {
        let spec = serde_json::to_value(ApiDoc::openapi()).unwrap();
        let version = |path: &str, method: &str| {
            spec["paths"][path][method]["parameters"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|p| p["name"] == "X-TSZ-Meaning")
        };
        for (path, method) in [
            ("/api/v1/admin/lexicon-next/entries/{id}", "put"),
            ("/api/v1/admin/lexicon-next/studio/chat", "post"),
            (
                "/api/v1/admin/lexicon/entries/{id}/relation-meanings",
                "get",
            ),
            ("/api/v1/dictionary/feedback", "post"),
        ] {
            let header = version(path, method).expect("meaning negotiation parameter");
            assert_eq!(header["in"], "header");
            assert_eq!(header["required"], true);
            assert_eq!(
                header["schema"],
                serde_json::json!({"type":"string","default":"v1","enum":["v1"]})
            );
        }
        assert!(version("/api/v1/auth/login", "post").is_none());
        for (path, method) in [
            ("/api/v1/admin/lexicon-next/capabilities", "get"),
            ("/api/v1/admin/lexicon-next/entries/{id}", "get"),
            ("/api/v1/admin/lexicon-next/entries/{id}", "put"),
            ("/api/v1/admin/lexicon-next/entries/{id}/view", "get"),
        ] {
            let params = spec["paths"][path][method]["parameters"]
                .as_array()
                .unwrap();
            for name in ["x-tsz-next-meaning-groups", "x-tsz-next-meaning-metadata"] {
                assert!(
                    params
                        .iter()
                        .any(|p| p["name"] == name && p["in"] == "header" && p["required"] != true),
                    "{method} {path} missing {name}"
                );
            }
        }
        let schemas = &spec["components"]["schemas"];
        assert_eq!(
            schemas["NextDraft"]["properties"]["meanings"]["items"]["$ref"],
            "#/components/schemas/NextMeaning"
        );
        assert!(
            schemas["NextDraft"]["required"]
                .as_array()
                .unwrap()
                .contains(&serde_json::json!("meanings"))
        );
        assert!(schemas["NextDraft"]["properties"].get("senses").is_none());
        assert!(schemas["NextMeaning"]["properties"]["meaning_group_id"].is_object());
        assert!(schemas["LookupCandidate"]["properties"]["meanings"].is_object());
        assert!(schemas["QuestionSource"]["properties"]["meaning_id"].is_object());
        assert!(schemas["DictationCandidate"]["properties"]["meaning_id"].is_object());
        assert!(
            schemas["NextAgentSection"]["enum"]
                .as_array()
                .unwrap()
                .contains(&serde_json::json!("meanings"))
        );
        assert!(
            spec["paths"]["/api/v1/admin/lexicon/entries/{id}/relation-meanings"]["get"]
                .is_object()
        );
    }

    #[test]
    fn library_space_path_parameter_resolves_to_its_wire_enum() {
        let spec = serde_json::to_value(ApiDoc::openapi()).unwrap();
        let parameters = &spec["paths"]["/api/v1/me/wordlist-library/{space}"]["get"]["parameters"];
        let parameter = parameters
            .as_array()
            .unwrap()
            .iter()
            .find(|parameter| parameter["name"] == "space" && parameter["in"] == "path")
            .unwrap();
        assert_eq!(
            parameter["schema"]["$ref"],
            "#/components/schemas/LibrarySpace"
        );
        let schema = &spec["components"]["schemas"]["LibrarySpace"];
        assert_eq!(schema["type"], "string");
        assert_eq!(schema["enum"], serde_json::json!(["owned", "favorites"]));
    }

    /// spec 能生成、能序列化，且示范接口 + 安全方案都在。
    /// 往上加接口时若忘了在 `paths(...)` 登记，这里的断言会替你兜住。
    #[test]
    fn openapi_spec_is_well_formed() {
        let spec = ApiDoc::openapi();
        let json = serde_json::to_value(&spec).expect("spec 应能序列化为 JSON");

        for (path, item) in json["paths"].as_object().unwrap() {
            for (method, operation) in item.as_object().unwrap() {
                if let Some(responses) = operation.get("responses").and_then(|v| v.as_object()) {
                    for (status, response) in responses {
                        assert!(
                            response.get("$ref").is_some()
                                || response.get("description").is_some_and(|v| v.is_string()),
                            "OpenAPI 3.1 response requires a description: {method} {path} {status}"
                        );
                    }
                }
            }
        }

        // 所有已标注路由都在（注意带 nest 前缀）。漏登记会在这里失败。
        for (method, path) in [
            ("post", "/api/v1/auth/login"),
            ("post", "/api/v1/auth/login-otp"),
            ("post", "/api/v1/auth/refresh"),
            ("post", "/api/v1/auth/logout"),
            ("get", "/api/v1/auth/me"),
            ("post", "/api/v1/auth/register"),
            ("post", "/api/v1/otp/send"),
            ("post", "/api/v1/admin/auth/login"),
            ("post", "/api/v1/admin/auth/refresh"),
            ("post", "/api/v1/admin/auth/login-code"),
            ("post", "/api/v1/admin/auth/logout"),
            ("post", "/api/v1/admin/auth/logout-all"),
            ("post", "/api/v1/admin/auth/change-password"),
            ("get", "/api/v1/admin/profile"),
            ("patch", "/api/v1/admin/profile/preferences"),
            ("post", "/api/v1/admin/admins"),
            ("post", "/api/v1/admin/admins/create-code"),
            ("get", "/api/v1/admin/admins"),
            ("patch", "/api/v1/admin/admins/{admin_id}/status"),
            ("post", "/api/v1/admin/admins/{admin_id}/reset-password"),
            ("get", "/api/v1/admin/users"),
            ("get", "/api/v1/admin/users/{id}"),
            ("patch", "/api/v1/admin/users/{id}"),
            ("patch", "/api/v1/admin/users/{id}/status"),
            ("get", "/api/v1/admin/settings/parts-of-speech/catalog"),
            ("get", "/api/v1/admin/settings/parts-of-speech"),
            ("post", "/api/v1/admin/settings/parts-of-speech"),
            ("patch", "/api/v1/admin/settings/parts-of-speech/{id}"),
            ("delete", "/api/v1/admin/settings/parts-of-speech/{id}"),
            (
                "get",
                "/api/v1/admin/settings/parts-of-speech/{id}/sub-parts",
            ),
            (
                "post",
                "/api/v1/admin/settings/parts-of-speech/{id}/sub-parts",
            ),
            (
                "patch",
                "/api/v1/admin/settings/parts-of-speech/{id}/sub-parts/{sub_id}",
            ),
            (
                "delete",
                "/api/v1/admin/settings/parts-of-speech/{id}/sub-parts/{sub_id}",
            ),
            ("get", "/api/v1/admin/lexicon/entries"),
            ("get", "/api/v1/admin/lexicon/entries/stats"),
            ("get", "/api/v1/admin/lexicon/entries/related-search"),
            ("post", "/api/v1/admin/lexicon/detections"),
            (
                "get",
                "/api/v1/admin/lexicon/surface-match-snapshots/{snapshot_id}",
            ),
            ("post", "/api/v1/admin/lexicon/entries"),
            ("get", "/api/v1/admin/lexicon/entries/{id}"),
            (
                "post",
                "/api/v1/admin/lexicon/entries/{id}/steps/forms/impact",
            ),
            ("put", "/api/v1/admin/lexicon/entries/{id}/steps/forms"),
            ("put", "/api/v1/admin/lexicon/entries/{id}/steps/meanings"),
            ("post", "/api/v1/admin/lexicon/entries/{id}/validate"),
            ("post", "/api/v1/admin/lexicon/entries/{id}/publications"),
        ] {
            assert!(
                json["paths"][path][method].is_object(),
                "{} {} 应出现在 spec 中",
                method.to_uppercase(),
                path
            );
        }
        // Bearer 安全方案已注入
        assert_eq!(
            json["components"]["securitySchemes"]["bearer_auth"]["scheme"],
            "bearer"
        );
        let admin_word_required = json["components"]["schemas"]["AdminWordV3"]["required"]
            .as_array()
            .expect("AdminWordV3 应声明必填响应字段");
        assert!(
            admin_word_required
                .iter()
                .any(|value| value == "has_unpublished_changes"),
            "has_unpublished_changes 每次响应都会返回，OpenAPI 也必须标为 required"
        );
        // 响应 DTO 已登记
        assert!(
            json["components"]["schemas"]["UserProfile"].is_object(),
            "UserProfile schema 应出现在 spec 中"
        );
        assert!(
            json["components"]["schemas"]["RefreshResponse"].is_object(),
            "RefreshResponse schema 应出现在 spec 中（refresh 响应含 refresh_token_expires_at，不是裸 Token）"
        );
        let login = &json["paths"]["/api/v1/auth/login"]["post"];
        for status in ["429", "503"] {
            assert_eq!(
                login["responses"][status]["content"]["application/problem+json"]["schema"]["$ref"],
                "#/components/schemas/ProblemDetails"
            );
        }
        assert_eq!(
            login["responses"]["429"]["headers"]["Retry-After"]["schema"]["type"],
            "integer"
        );
        let codes = json["components"]["schemas"]["ErrorCode"]["enum"]
            .as_array()
            .unwrap();
        for code in ["login_rate_limited", "login_unavailable"] {
            assert!(codes.iter().any(|value| value == code));
        }
        let register = &json["paths"]["/api/v1/auth/register"]["post"];
        assert_eq!(
            register["summary"], "POST /api/v1/auth/register",
            "register 摘要不得残留旧 /user/register 路径"
        );
        assert!(
            register["description"]
                .as_str()
                .is_some_and(|text| text.contains("注册成功无需再次调用登录接口")),
            "register 描述应明确注册成功已经建立会话"
        );
        assert_eq!(
            register["requestBody"]["content"]["application/json"]["schema"]["$ref"],
            "#/components/schemas/RegisterRequest",
            "register 应引用 auth 域的请求 DTO"
        );
        assert_eq!(
            register["responses"]["201"]["content"]["application/json"]["schema"]["$ref"],
            "#/components/schemas/LoginResponse",
            "register 成功应直接返回登录响应"
        );
        let register_required = json["components"]["schemas"]["RegisterRequest"]["required"]
            .as_array()
            .expect("RegisterRequest 应声明必填字段");
        for field in ["password", "code"] {
            assert!(
                register_required.iter().any(|value| value == field),
                "RegisterRequest 应要求 {field}"
            );
        }
        for field in ["phone", "email"] {
            assert!(!register_required.iter().any(|value| value == field));
            assert_eq!(
                json["components"]["schemas"]["RegisterRequest"]["properties"][field]["type"],
                serde_json::json!(["string", "null"])
            );
        }
        assert!(
            json["components"]["schemas"]["RegisterRequest"]["description"]
                .as_str()
                .unwrap()
                .contains("恰好提供一种")
        );
        let change_password = &json["paths"]["/api/v1/admin/auth/change-password"]["post"];
        assert_eq!(
            change_password["requestBody"]["content"]["application/json"]["schema"]["$ref"],
            "#/components/schemas/ChangePasswordRequest",
            "change-password 应引用明确的请求 DTO"
        );
        assert_eq!(
            change_password["security"][0]["bearer_auth"],
            serde_json::json!([]),
            "change-password 必须声明 Bearer 鉴权"
        );
        let change_password_required =
            json["components"]["schemas"]["ChangePasswordRequest"]["required"]
                .as_array()
                .expect("ChangePasswordRequest 应声明必填字段");
        for field in ["current_password", "new_password"] {
            assert!(
                change_password_required.iter().any(|value| value == field),
                "ChangePasswordRequest 应要求 {field}"
            );
        }
        // profile 响应：flatten+inline 的 4 字段概要 + permissions + preferences 必须都出现在
        // schema 里（utoipa 对 serde flatten 字段需要 #[schema(inline)]，漏了 spec 会缺概要字段）。
        let profile_props = &json["components"]["schemas"]["AdminProfileResponse"]["properties"];
        for field in [
            "id",
            "phone",
            "display_name",
            "role",
            "permissions",
            "preferences",
        ] {
            assert!(
                profile_props[field].is_object(),
                "AdminProfileResponse schema 应含 {field} 字段（flatten 展开后），实际：{profile_props}"
            );
        }

        let create_admin = &json["paths"]["/api/v1/admin/admins"]["post"];
        assert_eq!(
            create_admin["security"][0]["bearer_auth"],
            serde_json::json!([]),
            "创建管理员接口必须声明 Bearer 鉴权"
        );
        assert_eq!(
            create_admin["requestBody"]["content"]["application/json"]["schema"]["$ref"],
            "#/components/schemas/CreateAdminRequest",
            "创建管理员接口应引用明确的请求 DTO"
        );
        assert_eq!(
            create_admin["responses"]["201"]["content"]["application/json"]["schema"]["$ref"],
            "#/components/schemas/CreateAdminResponse",
            "创建管理员接口的 201 应引用明确的响应 DTO"
        );
        for status in ["400", "401", "403", "409", "500", "503"] {
            assert!(
                create_admin["responses"][status].is_object(),
                "创建管理员接口应声明 {status} 响应"
            );
        }
        let required = json["components"]["schemas"]["CreateAdminRequest"]["required"]
            .as_array()
            .expect("CreateAdminRequest 应声明必填字段");
        for field in ["phone", "code"] {
            assert!(
                required.iter().any(|value| value == field),
                "CreateAdminRequest 应要求 {field}"
            );
        }
        assert!(
            !required.iter().any(|value| value == "display_name"),
            "display_name 可由系统生成，不应标记为必填"
        );

        let create_admin_code = &json["paths"]["/api/v1/admin/admins/create-code"]["post"];
        assert_eq!(
            create_admin_code["security"][0]["bearer_auth"],
            serde_json::json!([]),
            "创建管理员发码接口必须声明 Bearer 鉴权"
        );
        for status in ["202", "401", "403", "429", "503"] {
            assert!(
                create_admin_code["responses"][status].is_object(),
                "创建管理员发码接口应声明 {status} 响应"
            );
        }

        let list_admins = &json["paths"]["/api/v1/admin/admins"]["get"];
        assert_eq!(
            list_admins["security"][0]["bearer_auth"],
            serde_json::json!([]),
            "管理员列表接口必须声明 Bearer 鉴权"
        );
        for status in ["200", "400", "401", "403", "500"] {
            assert!(
                list_admins["responses"][status].is_object(),
                "管理员列表接口应声明 {status} 响应"
            );
        }

        let parameters = list_admins["parameters"]
            .as_array()
            .expect("管理员列表接口应声明查询参数");
        for name in ["role", "phone", "display_name", "page", "page_size"] {
            assert!(
                parameters
                    .iter()
                    .any(|parameter| parameter["name"] == name && parameter["in"] == "query"),
                "管理员列表接口应声明 query 参数 {name}"
            );
        }
        let page = parameters
            .iter()
            .find(|parameter| parameter["name"] == "page")
            .expect("管理员列表接口应声明 page");
        assert_eq!(page["schema"]["default"], 1);
        assert_eq!(page["schema"]["minimum"], 1);
        let page_size = parameters
            .iter()
            .find(|parameter| parameter["name"] == "page_size")
            .expect("管理员列表接口应声明 page_size");
        assert_eq!(page_size["schema"]["default"], 20);
        assert_eq!(page_size["schema"]["minimum"], 1);
        assert_eq!(page_size["schema"]["maximum"], 100);

        let list_schema_ref =
            list_admins["responses"]["200"]["content"]["application/json"]["schema"]["$ref"]
                .as_str()
                .expect("管理员列表 200 响应应引用分页响应 schema");
        let list_schema_name = list_schema_ref
            .strip_prefix("#/components/schemas/")
            .expect("管理员列表响应应引用 components schema");
        let list_properties = &json["components"]["schemas"][list_schema_name]["properties"];
        assert!(list_properties["items"].is_object());
        assert!(list_properties["pagination"].is_object());

        let pagination_properties = &json["components"]["schemas"]["PaginationMeta"]["properties"];
        for field in ["page", "page_size", "total", "total_pages"] {
            assert!(
                pagination_properties[field].is_object(),
                "PaginationMeta schema 应包含 {field}"
            );
        }
        assert!(
            json["components"]["schemas"]["AdminAccountAdminResponse"]["properties"]["created_by"]
                .is_object(),
            "管理员公开响应 schema 应包含 created_by"
        );

        let list_users = &json["paths"]["/api/v1/admin/users"]["get"];
        assert_eq!(
            list_users["security"][0]["bearer_auth"],
            serde_json::json!([]),
            "用户列表接口必须声明 Bearer 鉴权"
        );
        for status in ["200", "400", "401", "403", "500"] {
            assert!(
                list_users["responses"][status].is_object(),
                "用户列表接口应声明 {status} 响应"
            );
        }
        let user_parameters = list_users["parameters"]
            .as_array()
            .expect("用户列表接口应声明查询参数");
        for name in [
            "is_online",
            "role",
            "q",
            "registered_from",
            "registered_to",
            "page",
            "page_size",
        ] {
            assert!(
                user_parameters
                    .iter()
                    .any(|parameter| parameter["name"] == name && parameter["in"] == "query"),
                "用户列表接口应声明 query 参数 {name}"
            );
        }
        for parameter in user_parameters {
            assert_ne!(
                parameter["required"],
                serde_json::json!(true),
                "用户列表筛选参数都应可选：{parameter}"
            );
        }
        assert_eq!(
            list_users["responses"]["200"]["content"]["application/json"]["schema"]["$ref"],
            "#/components/schemas/AdminUserListResponse"
        );
        let user_list_properties =
            &json["components"]["schemas"]["AdminUserListResponse"]["properties"];
        assert_eq!(user_list_properties["online_count"]["type"], "integer");
        assert!(user_list_properties["items"].is_object());
        assert!(user_list_properties["page"].is_object());
        let user_properties =
            &json["components"]["schemas"]["AdminAccountUserResponse"]["properties"];
        assert_eq!(user_properties["is_online"]["type"], "boolean");
        for field in [
            "id",
            "phone",
            "email",
            "display_name",
            "avatar_url",
            "roles",
            "learning_settings",
            "status",
            "created_at",
            "updated_at",
        ] {
            assert!(
                user_properties[field].is_object(),
                "AdminAccountUserResponse schema 应包含 {field}"
            );
        }
        let user_required = json["components"]["schemas"]["AdminAccountUserResponse"]["required"]
            .as_array()
            .expect("AdminAccountUserResponse required 应为数组");
        for field in ["phone", "email"] {
            assert_eq!(
                user_properties[field]["type"], "string",
                "{field} 应为可选的非 null string"
            );
            assert!(
                !user_required.iter().any(|required| required == field),
                "{field} 不应出现在 required 中"
            );
        }
        assert!(
            !user_required
                .iter()
                .any(|field| field == "learning_settings"),
            "无 users.read_basic 时应省略 learning_settings"
        );
        let learning_settings_variants = user_properties["learning_settings"]["oneOf"]
            .as_array()
            .expect("learning_settings 应为可空的学习配置");
        assert!(
            learning_settings_variants
                .iter()
                .any(|schema| schema["type"] == "null"),
            "已授权但未配置时 learning_settings 应允许 null"
        );
        assert!(
            learning_settings_variants
                .iter()
                .any(|schema| { schema["$ref"] == "#/components/schemas/LearningSettings" })
        );
        // 三条单用户端点：鉴权 + 路径参数 + 与列表条目同一个响应 schema。
        for (method, path) in [
            ("get", "/api/v1/admin/users/{id}"),
            ("patch", "/api/v1/admin/users/{id}"),
            ("patch", "/api/v1/admin/users/{id}/status"),
        ] {
            let operation = &json["paths"][path][method];
            assert_eq!(
                operation["security"][0]["bearer_auth"],
                serde_json::json!([]),
                "{method} {path} 必须声明 Bearer 鉴权"
            );
            assert!(
                operation["parameters"]
                    .as_array()
                    .expect("应声明路径参数")
                    .iter()
                    .any(|parameter| parameter["name"] == "id"
                        && parameter["in"] == "path"
                        && parameter["required"] == serde_json::json!(true)),
                "{method} {path} 应声明必填的 path 参数 id"
            );
            for status in ["200", "401", "403", "404"] {
                assert!(
                    operation["responses"][status].is_object(),
                    "{method} {path} 应声明 {status} 响应"
                );
            }
            assert_eq!(
                operation["responses"]["200"]["content"]["application/json"]["schema"]["$ref"],
                "#/components/schemas/AdminAccountUserResponse",
                "{method} {path} 应返回与列表条目同形状的 AdminUser"
            );
        }

        assert!(
            json["paths"]["/api/v1/admin/admins/users"].is_null(),
            "用户列表不得继续暴露在错误的 /api/v1/admin/admins/users 路径"
        );
    }

    #[test]
    fn surface_match_expand_contract_is_documented_without_enabling_creation() {
        let json = serde_json::to_value(ApiDoc::openapi()).unwrap();
        let schemas = &json["components"]["schemas"];
        let path =
            &json["paths"]["/api/v1/admin/lexicon/surface-match-snapshots/{snapshot_id}"]["get"];

        assert_eq!(
            path["responses"]["200"]["content"]["application/json"]["schema"]["$ref"],
            "#/components/schemas/SurfaceMatchPageV3"
        );
        for status in ["400", "401", "403", "410", "503"] {
            assert_eq!(
                path["responses"][status]["content"]["application/problem+json"]["schema"]["$ref"],
                "#/components/schemas/ProblemDetails"
            );
        }
        assert!(path["parameters"].as_array().is_some_and(|parameters| {
            parameters.iter().any(|parameter| {
                parameter["name"] == "cursor"
                    && parameter["in"] == "query"
                    && parameter["required"] == true
            })
        }));

        let relation_source = schemas["ExistingSurfaceSourceV2"]["oneOf"]
            .as_array()
            .unwrap()
            .iter()
            .find(|branch| branch["properties"]["source_kind"]["enum"][0] == "relation")
            .expect("关联词维度必须有独立的 source_kind 分支");
        for field in [
            "relation_type",
            "referencing_word_id",
            "referencing_headword",
            "referencing_status",
        ] {
            assert!(
                relation_source["required"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|required| required == field),
                "relation 分支必须带 {field}，前端才说得出是近义词还是反义词"
            );
        }
        assert_eq!(
            relation_source["properties"]["relation_type"]["$ref"],
            "#/components/schemas/RelationTypeV2"
        );
        for schema_name in [
            "ExistingSurfaceMatchV2",
            "RelationReferencePreviewV2",
            "RelationReferenceSummaryV2",
        ] {
            assert_eq!(
                schemas[schema_name]["additionalProperties"], false,
                "{schema_name} 必须拒绝未知字段"
            );
        }
        let relation_preview = &schemas["RelationReferencePreviewV2"];
        assert!(
            relation_preview["required"]
                .as_array()
                .unwrap()
                .iter()
                .any(|field| field == "source_status")
        );
        assert_eq!(
            relation_preview["properties"]["source_status"]["$ref"],
            "#/components/schemas/AdminWordStatus"
        );
        for schema_name in ["SurfaceMatchCandidateV2", "ExistingSurfaceSourceV2"] {
            for branch in schemas[schema_name]["oneOf"].as_array().unwrap() {
                assert_eq!(
                    branch["additionalProperties"], false,
                    "{schema_name} 的每个 tagged-union 分支必须拒绝未知字段"
                );
            }
        }
        assert!(
            json["paths"]["/api/v1/admin/lexicon/entries/{id}/steps/forms"]["put"]
                ["responses"]["410"]
                .is_object()
        );
        assert!(
            json["paths"]["/api/v1/admin/lexicon/entries/{id}/steps/forms/impact"]["post"]
                ["responses"]["410"]
                .is_null(),
            "impact preview 不消费 snapshot token，不应声明不可达的 410"
        );
        let problem_meta = &schemas["ProblemMeta"]["properties"];
        for field in [
            "surface_match_page",
            "current_policy_name",
            "current_policy_epoch",
        ] {
            assert!(problem_meta[field].is_object(), "ProblemMeta 缺少 {field}");
        }
    }

    #[test]
    fn problem_details_field_issues_use_the_v3_draft_issue_schema() {
        let json = serde_json::to_value(ApiDoc::openapi()).unwrap();
        assert_eq!(
            json["components"]["schemas"]["ProblemDetails"]["properties"]["field_issues"]["items"]
                ["$ref"],
            "#/components/schemas/V3DraftValidationIssue"
        );
        let schemas = &json["components"]["schemas"];
        let issue = &schemas["V3DraftValidationIssue"];
        for field in [
            "schema_version",
            "step",
            "node_id",
            "field",
            "code",
            "message",
        ] {
            assert!(
                issue["properties"][field].is_object(),
                "V3DraftValidationIssue 应稳定暴露 {field}"
            );
        }
        assert_eq!(
            issue["properties"]["code"]["$ref"],
            "#/components/schemas/V3ValidationIssueCode"
        );
        assert_eq!(
            schemas["ProblemMeta"]["properties"]["surface_match_page"]["$ref"],
            "#/components/schemas/SurfaceMatchPageV3"
        );
    }

    #[test]
    fn catalog_contract_is_documented() {
        let json = serde_json::to_value(ApiDoc::openapi()).unwrap();

        for (method, path, status, schema) in [
            (
                "get",
                "/api/v1/admin/settings/parts-of-speech/catalog",
                "200",
                Some("CatalogResponse"),
            ),
            (
                "get",
                "/api/v1/admin/settings/parts-of-speech",
                "200",
                Some("PaginatedResponse_PartOfSpeechConfig"),
            ),
            (
                "post",
                "/api/v1/admin/settings/parts-of-speech",
                "201",
                Some("PartOfSpeechConfig"),
            ),
            (
                "patch",
                "/api/v1/admin/settings/parts-of-speech/{id}",
                "200",
                Some("PartOfSpeechConfig"),
            ),
            (
                "delete",
                "/api/v1/admin/settings/parts-of-speech/{id}",
                "204",
                None,
            ),
            (
                "get",
                "/api/v1/admin/settings/parts-of-speech/{id}/sub-parts",
                "200",
                Some("SubPartListResponse"),
            ),
            (
                "post",
                "/api/v1/admin/settings/parts-of-speech/{id}/sub-parts",
                "201",
                Some("SubPartOfSpeechConfig"),
            ),
            (
                "patch",
                "/api/v1/admin/settings/parts-of-speech/{id}/sub-parts/{sub_id}",
                "200",
                Some("SubPartOfSpeechConfig"),
            ),
            (
                "delete",
                "/api/v1/admin/settings/parts-of-speech/{id}/sub-parts/{sub_id}",
                "204",
                None,
            ),
        ] {
            let operation = &json["paths"][path][method];
            assert_eq!(
                operation["security"][0]["bearer_auth"],
                serde_json::json!([]),
                "{method} {path} 必须声明管理员 Bearer 鉴权"
            );
            let response = &operation["responses"][status];
            assert!(
                response.is_object(),
                "{method} {path} 应声明成功状态 {status}"
            );
            match schema {
                Some(schema) => assert_eq!(
                    response["content"]["application/json"]["schema"]["$ref"],
                    format!("#/components/schemas/{schema}"),
                    "{method} {path} 成功响应 schema 漂移"
                ),
                None => assert!(
                    response.get("content").is_none(),
                    "{method} {path} 的 204 不得声明响应 body"
                ),
            }
        }

        for path in [
            "/api/v1/admin/settings/parts-of-speech/{id}",
            "/api/v1/admin/settings/parts-of-speech/{id}/sub-parts/{sub_id}",
        ] {
            let parameters = json["paths"][path]["delete"]["parameters"]
                .as_array()
                .expect("DELETE 应声明路径和 revision 参数");
            assert!(parameters.iter().any(|parameter| {
                parameter["name"] == "base_revision"
                    && parameter["in"] == "query"
                    && parameter["required"] == true
                    && parameter["schema"]["minimum"] == 1
            }));
        }

        for schema in [
            "CreatePartRequest",
            "UpdatePartRequest",
            "CreateSubPartRequest",
            "UpdateSubPartRequest",
        ] {
            assert_eq!(
                json["components"]["schemas"][schema]["additionalProperties"], false,
                "{schema} 必须拒绝未知或只读字段"
            );
        }

        for schema in ["UpdatePartRequest", "UpdateSubPartRequest"] {
            assert_eq!(
                json["components"]["schemas"][schema]["properties"]["base_revision"]["minimum"], 1,
                "{schema}.base_revision 必须在 OpenAPI 中声明正整数下界"
            );
        }

        for (schema, pattern) in [
            ("CreatePartRequest", "^[a-z][a-z0-9_]{0,31}$"),
            ("CreateSubPartRequest", "^[A-Z][A-Z0-9_-]{0,31}$"),
        ] {
            let code = &json["components"]["schemas"][schema]["properties"]["code"];
            assert_eq!(code["minLength"], 1);
            assert_eq!(code["maxLength"], 32);
            assert_eq!(code["pattern"], pattern);
        }

        let create_part_properties =
            &json["components"]["schemas"]["CreatePartRequest"]["properties"];
        for field in ["name_zh", "name_en"] {
            assert_eq!(create_part_properties[field]["minLength"], 1);
            assert_eq!(create_part_properties[field]["maxLength"], 64);
        }
        assert_eq!(create_part_properties["abbreviation"]["minLength"], 1);
        assert_eq!(create_part_properties["abbreviation"]["maxLength"], 16);

        let error_variants = json["components"]["schemas"]["ErrorCode"]["enum"]
            .as_array()
            .expect("ErrorCode 应生成枚举 schema");
        for code in [
            "invalid_path_parameter",
            "invalid_part_of_speech",
            "part_of_speech_not_found",
            "sub_part_of_speech_not_found",
            "part_of_speech_conflict",
            "sub_part_of_speech_conflict",
            "revision_conflict",
            "part_of_speech_in_use",
            "sub_part_of_speech_in_use",
        ] {
            assert!(
                error_variants.iter().any(|value| value == code),
                "ErrorCode schema 缺少 {code}"
            );
        }
    }

    #[test]
    fn form_sharing_contract_is_documented() {
        let spec = serde_json::to_value(ApiDoc::openapi()).unwrap();
        let path = "/api/v1/admin/settings/parts-of-speech/form-sharing";
        for method in ["get", "put"] {
            let operation = &spec["paths"][path][method];
            assert_eq!(
                operation["security"][0]["bearer_auth"],
                serde_json::json!([])
            );
            assert_eq!(
                operation["responses"]["200"]["content"]["application/json"]["schema"]["$ref"],
                "#/components/schemas/FormSharingTemplate"
            );
        }
        let schemas = &spec["components"]["schemas"];
        assert_eq!(
            schemas["CatalogResponse"]["properties"]["form_sharing"]["$ref"],
            "#/components/schemas/FormSharingTemplate"
        );
        assert_eq!(
            schemas["FormSharingGroup"]["properties"]["members"]["minItems"],
            2
        );
        assert_eq!(
            schemas["FormSharingGroup"]["properties"]["members"]["maxItems"],
            100
        );
        assert_eq!(
            schemas["UpdateFormSharingTemplate"]["properties"]["groups"]["maxItems"],
            100
        );
        assert_eq!(
            schemas["UpdateFormSharingTemplate"]["properties"]["base_revision"]["minimum"],
            1
        );
        for name in [
            "UpdateFormSharingTemplate",
            "FormSharingGroup",
            "FormSharingMember",
        ] {
            assert_eq!(schemas[name]["additionalProperties"], false);
        }
        for status in ["400", "401", "403", "409", "422", "500"] {
            assert!(spec["paths"][path]["put"]["responses"][status].is_object());
        }
    }

    /// cookie 契约必须写进 spec：refresh/logout 的入参是 Cookie 而非 body——
    /// 不声明的话，照 swagger 生成的客户端会以为这两个 POST 无需任何凭证，调用必 401。
    /// login/login-otp/refresh 的 200 同理要声明 Set-Cookie 响应头。
    #[test]
    fn cookie_contract_is_documented() {
        let spec = ApiDoc::openapi();
        let json = serde_json::to_value(&spec).expect("spec 应能序列化为 JSON");

        // refresh 与 logout 都声明了名为 refresh_token 的 Cookie 参数
        for path in ["/api/v1/auth/refresh", "/api/v1/auth/logout"] {
            let params = json["paths"][path]["post"]["parameters"]
                .as_array()
                .unwrap_or_else(|| panic!("{path} 应声明 parameters（refresh_token cookie）"));
            assert!(
                params
                    .iter()
                    .any(|p| p["name"] == "refresh_token" && p["in"] == "cookie"),
                "{path} 的 parameters 里应有 in=cookie 的 refresh_token，实际：{params:?}"
            );
        }

        // 下发 refresh cookie 的三个成功响应都声明了 Set-Cookie 头
        for (path, status) in [
            ("/api/v1/auth/login", "200"),
            ("/api/v1/auth/login-otp", "200"),
            ("/api/v1/auth/refresh", "200"),
            ("/api/v1/auth/logout", "204"),
        ] {
            assert!(
                json["paths"][path]["post"]["responses"][status]["headers"]["Set-Cookie"]
                    .is_object(),
                "{path} 的 {status} 响应应声明 Set-Cookie 头"
            );
        }

        // logout 已幂等化：spec 里不得再出现 401
        assert!(
            json["paths"]["/api/v1/auth/logout"]["post"]["responses"]["401"].is_null(),
            "logout 无失败分支，401 应从 spec 移除"
        );

        // —— admin 域同样的 cookie 契约（名字/路径与 C 端隔离，见 ADMIN_REFRESH_TOKEN_COOKIE）——
        // admin refresh 与 logout 都声明了 admin_refresh_token cookie 参数
        for path in ["/api/v1/admin/auth/refresh", "/api/v1/admin/auth/logout"] {
            let params = json["paths"][path]["post"]["parameters"]
                .as_array()
                .unwrap_or_else(|| {
                    panic!("{path} 应声明 parameters（admin_refresh_token cookie）")
                });
            assert!(
                params
                    .iter()
                    .any(|p| p["name"] == "admin_refresh_token" && p["in"] == "cookie"),
                "{path} 的 parameters 里应有 in=cookie 的 admin_refresh_token，实际：{params:?}"
            );
        }

        // admin login 200 / refresh 200 / logout 204 都声明了 Set-Cookie 头
        for (path, status) in [
            ("/api/v1/admin/auth/login", "200"),
            ("/api/v1/admin/auth/refresh", "200"),
            ("/api/v1/admin/auth/logout", "204"),
        ] {
            assert!(
                json["paths"][path]["post"]["responses"][status]["headers"]["Set-Cookie"]
                    .is_object(),
                "{path} 的 {status} 响应应声明 Set-Cookie 头"
            );
        }

        // admin login-code 的反枚举契约：只有 202 成功态，绝不能出现 401/403/429 等
        // 可探测态（那会把「这号是不是管理员」暴露成 oracle）。
        for leaky in ["401", "403", "423", "429"] {
            assert!(
                json["paths"]["/api/v1/admin/auth/login-code"]["post"]["responses"][leaky]
                    .is_null(),
                "admin login-code 反枚举契约：不得声明可探测状态码 {leaky}"
            );
        }
    }

    #[test]
    fn account_deletion_contract_is_documented() {
        let value = serde_json::to_value(ApiDoc::openapi()).expect("OpenAPI 应可序列化");
        let request = &value["paths"]["/api/v1/auth/account/deletion-code"]["post"];
        let confirm = &value["paths"]["/api/v1/auth/account"]["delete"];

        assert_eq!(
            request["requestBody"]["content"]["application/json"]["schema"]["$ref"],
            "#/components/schemas/AccountDeletionCodeRequest"
        );
        assert_eq!(
            confirm["requestBody"]["content"]["application/json"]["schema"]["$ref"],
            "#/components/schemas/ConfirmAccountDeletionRequest"
        );
        assert!(confirm["responses"]["401"]["content"]["application/problem+json"].is_object());
        for status in ["401", "409"] {
            assert!(
                confirm["responses"][status]["content"]["application/problem+json"].is_object(),
                "确认注销应声明 {status} Problem Details"
            );
        }
        for status in ["400", "401", "409", "422", "429", "500", "503"] {
            assert!(
                request["responses"][status]["content"]["application/problem+json"].is_object(),
                "申请注销码应声明 {status} Problem Details"
            );
        }
        assert!(confirm["responses"]["204"].is_null());
        let create = &value["paths"]["/api/v1/me/account-deletion"]["post"];
        assert_eq!(
            create["responses"]["202"]["content"]["application/json"]["schema"]["$ref"],
            "#/components/schemas/AccountDeletionRequest"
        );
        assert!(create["responses"]["202"]["headers"]["Set-Cookie"].is_null());
        assert!(
            value["paths"]["/api/v1/me/account-deletion/{id}/cancel"]["post"]["responses"]["200"]
                .is_object()
        );
        assert!(request["security"].is_array() && confirm["security"].is_array());
    }

    #[test]
    fn wordlist_reading_query_enums_are_registered_and_optional() {
        let doc = serde_json::to_value(ApiDoc::openapi()).unwrap();
        for path in [
            "/api/v1/wordlists/{id}/items",
            "/api/v1/me/wordlists/{id}/items",
        ] {
            let params = doc["paths"][path]["get"]["parameters"].as_array().unwrap();
            for (name, schema, values) in [
                (
                    "view",
                    "WordlistView",
                    serde_json::json!(["standard", "full"]),
                ),
                (
                    "sort",
                    "WordlistSort",
                    serde_json::json!(["author", "label_asc", "label_desc"]),
                ),
            ] {
                let param = params.iter().find(|p| p["name"] == name).unwrap();
                assert_eq!(param["required"], false);
                assert_eq!(
                    param["schema"]["$ref"],
                    format!("#/components/schemas/{schema}")
                );
                assert_eq!(
                    doc["components"]["schemas"][schema]["enum"], values,
                    "{path}: unresolved or incorrect {schema}"
                );
            }
        }
    }

    #[test]
    fn wordlist_management_stats_are_optional_and_non_null() {
        let doc = serde_json::to_value(ApiDoc::openapi()).unwrap();
        let params = doc["paths"]["/api/v1/admin/wordlists/management"]["get"]["parameters"]
            .as_array()
            .unwrap();
        let param = params
            .iter()
            .find(|p| p["name"] == "include_stats")
            .unwrap();
        assert_eq!(param["required"], false);
        assert_eq!(param["schema"]["type"], "boolean");
        let schema = &doc["components"]["schemas"]["AdminWordlist"];
        assert_eq!(schema["additionalProperties"], false);
        for (field, kind) in [
            ("has_custom_words", "boolean"),
            ("like_count", "integer"),
            ("favorite_count", "integer"),
        ] {
            assert_eq!(schema["properties"][field]["type"], kind);
            assert!(
                !schema["required"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|required| required == field)
            );
        }
        for field in ["like_count", "favorite_count"] {
            assert_eq!(schema["properties"][field]["minimum"].as_f64(), Some(0.0));
        }
    }

    #[test]
    fn wordlist_review_filter_enum_is_registered_and_optional() {
        let doc = serde_json::to_value(ApiDoc::openapi()).unwrap();
        let params = doc["paths"]["/api/v1/admin/wordlists/management"]["get"]["parameters"]
            .as_array()
            .unwrap();
        let param = params.iter().find(|p| p["name"] == "review_state").unwrap();
        assert_eq!(param["required"], false);
        assert_eq!(
            param["schema"]["$ref"],
            "#/components/schemas/WordlistReviewState"
        );
        assert_eq!(
            doc["components"]["schemas"]["WordlistReviewState"]["enum"],
            serde_json::json!(["none", "pending", "approved", "rejected"])
        );
    }

    #[test]
    fn related_search_v2_contract_has_registered_and_required_pagination_schemas() {
        let json = serde_json::to_value(ApiDoc::openapi()).expect("OpenAPI 应可序列化");
        let schemas = &json["components"]["schemas"];
        assert!(schemas["RelatedSearchMatchMode"].is_object());
        assert!(schemas["RelatedSearchLegacyResponse"].is_object());
        assert!(schemas["RelatedSearchV2Response"].is_object());
        assert_eq!(
            schemas["RelatedSearchLegacyResponse"]["additionalProperties"],
            false
        );
        assert_eq!(
            schemas["RelatedSearchV2Response"]["additionalProperties"],
            false
        );

        let required = schemas["RelatedSearchV2Response"]["required"]
            .as_array()
            .expect("V2 response 应声明 required");
        for field in ["results", "total", "next_cursor"] {
            assert!(
                required.iter().any(|value| value == field),
                "V2 response 缺少 required 字段 {field}"
            );
        }
        assert_eq!(
            schemas["RelatedSearchV2Response"]["properties"]["next_cursor"]["type"],
            serde_json::json!(["string", "null"])
        );
    }

    #[test]
    fn error_contract_is_documented() {
        let json = serde_json::to_value(ApiDoc::openapi()).unwrap();
        assert!(json["components"]["schemas"]["ErrorCode"].is_object());
        assert!(json["components"]["schemas"]["ProblemDetails"].is_object());

        let properties = &json["components"]["schemas"]["ProblemDetails"]["properties"];
        for field in ["type", "title", "status", "detail", "code", "field", "meta"] {
            assert!(properties[field].is_object(), "ProblemDetails 缺少 {field}");
        }
        assert!(json["components"]["schemas"]["ProblemMeta"].is_object());
        assert!(properties["error"].is_null());

        let schema = &json["paths"]["/api/v1/auth/register"]["post"]["responses"]["400"]["content"]
            ["application/problem+json"]["schema"];
        assert_eq!(schema["$ref"], "#/components/schemas/ProblemDetails");

        for (path_name, path) in json["paths"].as_object().unwrap() {
            for (method, operation) in path.as_object().unwrap() {
                if ![
                    "get", "put", "post", "delete", "options", "head", "patch", "trace",
                ]
                .contains(&method.as_str())
                {
                    continue;
                }
                for (status, response) in operation["responses"].as_object().unwrap() {
                    if status
                        .parse::<u16>()
                        .is_ok_and(|status| (400..600).contains(&status))
                    {
                        assert_eq!(
                            response["content"]["application/problem+json"]["schema"]["$ref"],
                            "#/components/schemas/ProblemDetails",
                            "{method} {path_name} 的 {status} 应使用 ProblemDetails"
                        );
                        assert!(
                            response["content"]["application/json"].is_null(),
                            "错误响应不得继续声明 application/json"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn speech_preview_contract_is_documented_without_server_owned_fields() {
        let json = serde_json::to_value(ApiDoc::openapi()).unwrap();
        assert!(json["paths"]["/api/v1/admin/speech/voices"]["get"].is_object());
        assert!(json["paths"]["/api/v1/admin/speech/previews"]["post"].is_object());

        let request = &json["components"]["schemas"]["CreatePreviewRequest"]["properties"];
        for field in [
            "content",
            "voice_alias",
            "style",
            "rate_percent",
            "pitch_semitones",
        ] {
            assert!(request[field].is_object(), "试听请求缺少 {field}");
        }
        for forbidden in [
            "ssml",
            "provider_voice_id",
            "request_hash",
            "object_key",
            "audio",
            "audio_url",
        ] {
            assert!(request[forbidden].is_null(), "试听请求不得暴露 {forbidden}");
        }

        let voice = &json["components"]["schemas"]["VoiceResponse"]["properties"];
        assert!(voice["alias"].is_object());
        assert!(voice["provider"].is_null());
        assert!(voice["provider_voice_id"].is_null());
        assert!(voice["metadata"].is_object());
        let required = json["components"]["schemas"]["VoiceResponse"]["required"]
            .as_array()
            .unwrap();
        assert!(!required.iter().any(|field| field == "metadata"));
        let metadata = &json["components"]["schemas"]["VoiceMetadata"]["properties"];
        for field in [
            "provider_voice_id",
            "model",
            "age_group",
            "description",
            "personalities",
            "scenarios",
            "roles",
            "source_url",
            "checked_at",
        ] {
            assert!(metadata[field].is_object(), "音色元数据缺少 {field}");
        }
    }

    /// Approved C1 matrix: C01/C02/C05/C06, I12/I13/I14/I16 and R01a's
    /// contract-only publication gate. Successful V3 persistence/migration is deliberately C2.
    #[test]
    fn smart_lexicon_v3_c1_contract_is_versioned_closed_and_fail_closed() {
        let json = serde_json::to_value(ApiDoc::openapi()).expect("OpenAPI 应可序列化");
        let schemas = &json["components"]["schemas"];

        assert_eq!(
            schemas["AdminWordV3"]["properties"]["schema_version"]["enum"],
            serde_json::json!([3])
        );
        assert!(
            schemas["AdminWordV2"].is_null(),
            "V2 内容格式已下线，spec 里不应再有 AdminWordV2"
        );

        assert_eq!(
            schemas["WordConcreteFormV3"]["properties"]["form_type"]["pattern"],
            serde_json::json!("^[a-z][a-z0-9_]{0,31}$")
        );
        assert_eq!(
            schemas["WordEntryKindV3"]["enum"],
            serde_json::json!(["word", "phrase"])
        );
        assert_eq!(
            schemas["DialectModeV3"]["enum"],
            serde_json::json!(["unified", "distinguish"])
        );
        assert_eq!(
            schemas["WordFormGroupV3"]["properties"]["dialect_rules"]["$ref"],
            "#/components/schemas/DialectRulesV3"
        );
        assert_eq!(
            schemas["WordFormGroupV3"]["properties"]["scope"]["$ref"],
            "#/components/schemas/FormGroupScopeV3"
        );
        assert_eq!(
            schemas["FormGroupScopeV3"]["enum"],
            serde_json::json!(["general", "dedicated"])
        );
        for field in ["dialect_rules", "scope"] {
            assert!(
                schemas["WordFormGroupV3"]["required"]
                    .as_array()
                    .is_some_and(|required| required.iter().any(|item| item == field)),
                "WordFormGroupV3.{field} 必须必填"
            );
        }
        assert!(
            schemas["WordPosFormsV3"]["properties"]["dialect_rules"].is_null(),
            "英美配置已下沉到变化组，词性上不再有 dialect_rules"
        );
        assert!(
            schemas["WordMeaningV3"]["properties"]["form_group_id"].is_object()
                && schemas["WordMeaningWritableV3"]["properties"]["form_group_id"].is_object()
        );
        assert_eq!(
            schemas["PronunciationNormalizationVersionV3"]["enum"],
            serde_json::json!(["nfkc_trim_lower_v1"])
        );
        let surface_match_branches = schemas["SurfaceMatchItemV3"]["oneOf"]
            .as_array()
            .expect("V3 surface match must be a oneOf union");
        assert_eq!(surface_match_branches.len(), 1);
        assert_eq!(
            surface_match_branches
                .iter()
                .map(|branch| {
                    branch["properties"]["match_kind"]["enum"][0]
                        .as_str()
                        .unwrap()
                })
                .collect::<std::collections::BTreeSet<_>>(),
            ["form_variant_v3"].into_iter().collect()
        );
        assert!(surface_match_branches.iter().all(|branch| {
            branch["additionalProperties"] == false
                && branch["required"]
                    .as_array()
                    .is_some_and(|required| required.iter().any(|field| field == "match_kind"))
        }));
        assert_eq!(schemas["FormSurfaceMatchV3"]["additionalProperties"], false);
        assert_eq!(
            schemas["FormSurfaceMatchV3"]["properties"]["entry_kind"]["$ref"],
            "#/components/schemas/WordEntryKindV3"
        );
        assert!(
            schemas["FormSurfaceMatchV3"]["required"]
                .as_array()
                .is_some_and(|required| required.iter().any(|field| field == "entry_kind"))
        );
        for schema in [
            "AdminWordV3",
            "AdminWordV3Envelope",
            "AdminWordDraftV3Envelope",
            "EntryLifecycleBatchResponse",
            "WordConcreteFormV3",
            "WordFormGroupMemberV3",
            "WordFormGroupV3",
            "DialectRulesV3",
            "WordPosFormsV3",
            "WordPronunciationV3",
            "ExpandedFormsStepContentV3",
            "SharedFormsStepContentV3",
            "RichTextVariantV3",
            "GrammarVariantV3",
            "VoiceProfileV3",
            "GrammarStructureV3",
            "WordSentenceLinkV3",
            "WordSentenceV3",
            "WordMeaningV3",
            "MeaningGroupV3",
            "WordPosMeaningsV3",
            "DraftMeaningsStepContentV3",
            "AdminWordListItemV3",
            "AdminWordListResponse",
            "FormsImpactItemV3",
            "FormsImpactResponseV3",
            "DraftValidationResponseV3",
            "AdminWordPublicationV3",
            "AdminWordPublicationEnvelope",
            "AdminWordPublicationListResponse",
            "InboundReferencesV3",
            "InboundReferenceV3",
            "InboundReferenceNodeV3",
            "InboundReferenceTargetV3",
            "InboundReferenceSourceV3",
        ] {
            assert_eq!(
                schemas[schema]["additionalProperties"], false,
                "{schema} 必须拒绝未声明字段"
            );
        }
        assert_eq!(
            schemas["AdminWordV3"]["properties"]["meanings"]["$ref"],
            "#/components/schemas/DraftMeaningsStepContentV3"
        );
        for (name, schema) in schemas.as_object().unwrap() {
            if !name.contains("V3") {
                continue;
            }
            if schema["type"] == "object" {
                assert_eq!(
                    schema["additionalProperties"], false,
                    "V3 object schema {name} 必须递归关闭 extra keys"
                );
            }
            if let Some(branches) = schema["oneOf"].as_array() {
                for branch in branches.iter().filter(|branch| branch["type"] == "object") {
                    assert_eq!(
                        branch["additionalProperties"], false,
                        "V3 union {name} 的 inline object branch 必须关闭 extra keys"
                    );
                }
            }
        }
        assert_eq!(
            schemas["SaveMeaningsStepInputV3"]["properties"]["content"]["$ref"],
            "#/components/schemas/DraftMeaningsStepContentWritableV3"
        );
        let sentence = &schemas["WordSentenceV3"];
        let sentence_required = sentence["required"]
            .as_array()
            .expect("V3 sentence response fields must be required");
        for field in ["zh_translations", "associations", "associations_state"] {
            assert!(
                sentence_required.iter().any(|required| required == field),
                "{field} must remain required in sentence responses"
            );
            assert!(sentence["properties"][field].is_object());
            if field != "zh_translations" {
                assert!(
                    schemas["WordSentenceWritableV3"]["properties"][field].is_null(),
                    "{field} must not exist in the strict meanings request shape"
                );
            }
        }
        // 变体级与候选级成分用词 B2 起停输出 / 恒空，spec 里必须先松成可选，
        // 否则前端 runtime schema 会在那次上线时集体 missing_required_property。
        for schema in [
            "WordCommonFormVariantV3",
            "WordUkFormVariantV3",
            "WordUsFormVariantV3",
            "PublishedSentenceTargetCandidateV3",
        ] {
            assert!(
                schemas[schema]["properties"]["component_usages"].is_object(),
                "{schema} must keep serialising component_usages during B1"
            );
            assert!(
                schemas[schema]["required"]
                    .as_array()
                    .is_none_or(|required| required
                        .iter()
                        .all(|field| field != "component_usages")),
                "{schema} must not require component_usages any more"
            );
        }
        // 释义级成分用词：请求与响应两侧同形、可选、单 meaning 上限 100。
        for schema in [
            "WordMeaningV3",
            "WordMeaningWritableV3",
            "SentenceTargetMeaningV3",
        ] {
            assert_eq!(
                schemas[schema]["properties"]["component_usages"]["maxItems"], 100,
                "{schema}.component_usages must declare the per-meaning limit"
            );
            assert!(
                schemas[schema]["required"]
                    .as_array()
                    .is_none_or(|required| required
                        .iter()
                        .all(|field| field != "component_usages")),
                "{schema}.component_usages must stay optional"
            );
        }
        assert!(
            schemas["AdminWordV3Capabilities"]["properties"]["meaning_component_usages"]
                .is_object(),
            "释义级成分用词能力位必须出现在 capabilities schema 里"
        );
        assert!(
            schemas["AdminWordV3Capabilities"]["required"]
                .as_array()
                .is_none_or(|required| required
                    .iter()
                    .all(|field| field != "meaning_component_usages")),
            "能力位关闭时该键缺席，因此不能是 required"
        );
        let response_relations = schemas["WordRelationV3"]["oneOf"]
            .as_array()
            .expect("relation response must be a strict union");
        let writable_relations = schemas["WordRelationWritableV3"]["oneOf"]
            .as_array()
            .expect("relation request must be a strict union");
        for field in ["target_headword", "target_gloss"] {
            assert!(
                writable_relations
                    .iter()
                    .all(|branch| branch["properties"][field].is_null()),
                "{field} must not exist in strict meanings request branches"
            );
            assert!(
                response_relations
                    .iter()
                    .any(|branch| branch["properties"][field].is_object()),
                "{field} must remain available in a bound relation response"
            );
        }
        for (name, branches) in [
            ("WordRelationV3", response_relations),
            ("WordRelationWritableV3", writable_relations),
        ] {
            assert!(
                branches
                    .iter()
                    .all(|branch| branch["additionalProperties"] == false),
                "{name} 的每个互斥分支都必须拒绝未声明字段"
            );
            assert!(
                branches.iter().any(|branch| {
                    branch["properties"]["pending_target_gloss"]["maxLength"] == 5000
                }),
                "{name} must retain the optional pending gloss contract"
            );
        }
        assert_eq!(
            schemas["WordSentenceAssociationV3"]["discriminator"]["propertyName"],
            "state"
        );
        let association_states = schemas["WordSentenceAssociationV3"]["oneOf"]
            .as_array()
            .expect("V3 associations must be a strict linked/pending union")
            .iter()
            .filter_map(|branch| branch["properties"]["state"]["enum"][0].as_str())
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(
            association_states,
            ["linked", "pending"].into_iter().collect()
        );
        assert!(
            schemas["WordSentenceAssociationV3"]["oneOf"]
                .as_array()
                .is_some_and(|branches| branches.iter().all(|branch| {
                    branch["properties"]["source_segments"].is_object()
                        && branch["properties"]["source_range"].is_null()
                }))
        );
        // 富文本正文与 lexicon.text_variants.plain_text 的 CHECK 同为 5000 码点；
        // 词头那条 200 码点的限制不适用于正文。
        for schema in ["RichTextV1V3", "RichTextV2V3"] {
            assert_eq!(schemas[schema]["properties"]["text"]["maxLength"], 5000);
        }
        assert_eq!(
            schemas["RichTextEmphasisLevel"]["enum"],
            serde_json::json!(["strong", "function", "core", "grammar"]),
            "语法结构三分类是 wire 契约，strong 仅为存量兼容值"
        );
        // 连读两端的宽度是可选新增字段：缺省即 1，缺省值不上 wire，
        // 存量客户端的 additionalProperties: false 才不会把响应判为非法。
        let liaison = schemas["RichTextAnnotationV3"]["oneOf"]
            .as_array()
            .expect("V3 注解必须是严格 union")
            .iter()
            .find(|branch| branch["properties"]["type"]["enum"][0] == "liaison")
            .expect("V3 注解必须含 liaison 分支");
        assert_eq!(
            liaison["required"],
            serde_json::json!(["start", "end", "type"])
        );
        for field in ["start_len", "end_len"] {
            assert_eq!(liaison["properties"][field]["default"], 1);
            assert_eq!(liaison["properties"][field]["minimum"], 1);
        }
        for (schema, field) in [
            ("RichTextV1V3", "spans"),
            ("RichTextV1V3", "liaisons"),
            ("RichTextV2V3", "annotations"),
        ] {
            assert_eq!(schemas[schema]["properties"][field]["maxItems"], 2000);
        }
        assert!(
            schemas["RichTextAnnotationV3"]["oneOf"]
                .as_array()
                .is_some_and(|branches| branches.len() == 10
                    && branches
                        .iter()
                        .all(|branch| branch["additionalProperties"] == false))
        );
        for kind in ["italic", "bold", "underline"] {
            let format = schemas["RichTextAnnotationV3"]["oneOf"]
                .as_array()
                .unwrap()
                .iter()
                .find(|branch| branch["properties"]["type"]["enum"][0] == kind)
                .unwrap();
            assert_eq!(
                format["required"],
                serde_json::json!(["start", "end", "type"])
            );
            assert_eq!(format["properties"].as_object().unwrap().len(), 3);
        }

        // 音色 / 语速：挂在语法结构变体与英文文本变体上，两处都是可选字段，
        // 未配置时不出现在响应里（`skip_serializing_if`）。
        for schema in ["GrammarVariantV3", "RichTextVariantV3"] {
            assert_eq!(
                schemas[schema]["properties"]["voice_profile"]["$ref"],
                "#/components/schemas/VoiceProfileV3"
            );
            assert!(
                !schemas[schema]["required"]
                    .as_array()
                    .expect("V3 变体必须声明 required")
                    .iter()
                    .any(|field| field == "voice_profile"),
                "{schema}.voice_profile 必须是可选字段"
            );
        }
        assert_eq!(
            schemas["VoiceProfileV3"]["required"],
            serde_json::json!(["voices"])
        );
        assert!(
            serde_json::from_value::<crate::lexicon::dto::VoiceProfileV3>(
                serde_json::json!({"voice_ids": ["old"], "rate_percent": 0})
            )
            .is_err()
        );
        assert_eq!(
            schemas["VoiceProfileV3"]["properties"]["voices"]["maxItems"],
            2000
        );
        assert_eq!(schemas["EnglishLocale"]["pattern"], "^en-[A-Z]{2}$");
        assert_eq!(
            schemas["DictionaryAudio"]["properties"]["accent_group"]["$ref"],
            "#/components/schemas/AccentGroup"
        );
        assert!(
            !schemas["DictionaryAudio"]["required"]
                .as_array()
                .unwrap()
                .iter()
                .any(|field| field == "accent_group")
        );
        assert_eq!(
            schemas["VoiceSettingV3"]["properties"]["rate_percent"]["minimum"],
            -50
        );
        assert_eq!(
            schemas["VoiceSettingV3"]["properties"]["rate_percent"]["maximum"],
            100
        );
        assert!(
            schemas["V3ValidationIssueCode"]["enum"]
                .as_array()
                .is_some_and(|codes| codes.iter().any(|code| code == "voice_profile_invalid")),
            "ErrorCode 目录应冻结 voice_profile_invalid"
        );
        assert!(
            schemas["AdminWordV3"]["properties"]["compatibility"].is_null(),
            "legacy headword 兼容字段已随 V2 下线"
        );
        assert_eq!(
            schemas["RelatedWordResultV3"]["properties"]["meanings"]["items"]["$ref"],
            "#/components/schemas/RelatedWordMeaningV3"
        );
        for schema in [
            "AdminWordListPage",
            "ProblemDetails",
            "ProblemMeta",
            "ProblemReferenceLocation",
            "WordSentenceTranslationV3",
        ] {
            assert_eq!(schemas[schema]["additionalProperties"], false);
        }
        // 译文语言必须是可选字段：前端先于后端部署那一版还读不到 `language`，
        // 一旦进了 required，旧响应会被前端的 V3 运行时校验整条拒收。
        assert_eq!(
            schemas["WordSentenceTranslationV3"]["properties"]["language"]["$ref"],
            "#/components/schemas/TranslationLanguageV3"
        );
        assert!(
            !schemas["WordSentenceTranslationV3"]["required"]
                .as_array()
                .expect("译文必须声明 required")
                .iter()
                .any(|field| field == "language"),
            "WordSentenceTranslationV3.language 必须是可选字段"
        );
        let pronunciation = &schemas["WordPronunciationV3"];
        assert!(
            !pronunciation["required"]
                .as_array()
                .unwrap()
                .iter()
                .any(|field| field == "style"),
            "draft pronunciation 必须能表达未选择 style"
        );
        assert_eq!(
            pronunciation["properties"]["dict_phonetic"]["maxLength"],
            200
        );
        assert_eq!(pronunciation["properties"]["actual_pron"]["maxLength"], 200);
        assert_eq!(
            schemas["WordCommonFormVariantV3"]["properties"]["spelling"]["maxLength"],
            200
        );
        assert_eq!(
            schemas["FormsStepRepresentationV3"]["oneOf"],
            serde_json::json!([
                {"$ref": "#/components/schemas/SharedFormsStepContentV3"},
                {"$ref": "#/components/schemas/ExpandedFormsStepContentV3"}
            ])
        );
        for name in ["ExpandedFormsStepContentV3", "SharedFormsStepContentV3"] {
            assert_eq!(schemas[name]["properties"]["pos"]["maxItems"], 2000);
        }
        assert_eq!(
            schemas["AdminWordDraftV3Envelope"]["properties"]["retired_stable_nodes"]["items"]["$ref"],
            "#/components/schemas/RetiredStableNodeV3"
        );
        for node_type in [
            "form_group",
            "membership",
            "form",
            "variant",
            "pronunciation",
            "surface",
            "publication",
        ] {
            assert!(
                schemas["FormsImpactNodeTypeV3"]["enum"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|value| value == node_type)
            );
        }
        assert_eq!(
            schemas["FormsImpactResponseV3"]["properties"]["affected"]["items"]["$ref"],
            "#/components/schemas/FormsImpactItemV3"
        );
        let v3_surface_branches = schemas["SurfaceMatchPageV3"]["oneOf"]
            .as_array()
            .expect("V3 surface page 应为严格三分支");
        assert_eq!(v3_surface_branches.len(), 3);
        assert!(v3_surface_branches.iter().all(|branch| {
            branch["additionalProperties"] == false
                && branch["properties"]["matched_entry_contexts"].is_object()
                && branch["properties"]["confirmation_reasons"].is_object()
                && branch["properties"]["continuation_policy"].is_object()
        }));
        assert!(
            v3_surface_branches
                .iter()
                .any(|branch| { branch["properties"]["policy_block_code"].is_object() })
        );
        for forbidden in [
            "base_form",
            "parent_form_id",
            "derived_from_form_id",
            "sort_order",
            "headwords",
        ] {
            assert!(
                schemas["WordConcreteFormV3"]["properties"][forbidden].is_null(),
                "V3 concrete form 不得暴露 {forbidden}"
            );
            assert!(
                schemas["SaveFormsStepInputV3"]["properties"][forbidden].is_null(),
                "V3 forms 写契约不得暴露 {forbidden}"
            );
        }
        let regional = schemas["WordRegionalVariantsV3"]["oneOf"]
            .as_array()
            .expect("地区形状应为 oneOf");
        assert_eq!(regional.len(), 3);
        assert!(
            regional
                .iter()
                .all(|branch| branch["additionalProperties"] == false)
        );
        assert_eq!(
            schemas["WordRegionalVariantsV3"]["discriminator"]["propertyName"],
            "mode"
        );
        assert_eq!(
            regional[0]["required"],
            serde_json::json!(["common", "mode"])
        );
        assert_eq!(
            regional[1]["required"],
            serde_json::json!(["uk", "us", "mode"])
        );

        assert_eq!(
            regional[2]["properties"]["mode"]["enum"],
            serde_json::json!(["uk_us_many"])
        );
        assert_eq!(
            regional[2]["required"],
            serde_json::json!(["uk", "us", "mode"])
        );
        for name in [
            "WordRegionalVariantsV3",
            "FormContentRegionalVariantsV3",
            "FormRegionalBindingsV3",
        ] {
            let branches = schemas[name]["oneOf"].as_array().unwrap();
            let many = branches
                .iter()
                .find(|branch| {
                    branch["properties"]["mode"]["enum"] == serde_json::json!(["uk_us_many"])
                })
                .unwrap();
            assert_eq!(many["additionalProperties"], false);
            for side in ["uk", "us"] {
                assert_eq!(many["properties"][side]["type"], "array");
                assert_eq!(many["properties"][side]["minItems"], 1);
                assert_eq!(many["properties"][side]["maxItems"], 2000);
            }
        }

        let paths = &json["paths"];
        assert_eq!(
            paths["/api/v1/admin/lexicon/detections"]["post"]["requestBody"]["content"]["application/json"]
                ["schema"]["$ref"],
            "#/components/schemas/DetectLexiconSurfaceV3Input"
        );
        assert_eq!(
            paths["/api/v1/admin/lexicon/detections"]["post"]["responses"]["200"]["content"]["application/json"]
                ["schema"]["$ref"],
            "#/components/schemas/DetectLexiconSurfaceResponseV3"
        );
        assert!(
            schemas["DetectLexiconSurfaceResponseV3"]["required"]
                .as_array()
                .is_some_and(|required| required.iter().any(|field| field == "schema_version")),
            "检测响应必须要求 literal schema_version=3"
        );
        let v3_detection = &schemas["DetectLexiconSurfaceResponseV3"]["properties"];
        assert_eq!(
            v3_detection["builtin_dictionary"]["$ref"],
            "#/components/schemas/BuiltinDictionaryEvidenceV3"
        );
        let matched_evidence = schemas["BuiltinDictionaryEvidenceV3"]["oneOf"]
            .as_array()
            .and_then(|branches| {
                branches.iter().find(|branch| {
                    branch["properties"]["status"]["enum"] == serde_json::json!(["matched"])
                })
            })
            .expect("V3 dictionary evidence must expose matched branch");
        for field in [
            "provider",
            "suggested_pos",
            "suggested_forms",
            "coverage",
            "provenance",
        ] {
            assert!(matched_evidence["properties"][field].is_object());
        }
        assert_eq!(
            matched_evidence["properties"]["suggested_forms"]["items"]["$ref"],
            "#/components/schemas/SuggestedConcreteFormV3"
        );
        assert!(paths["/api/v1/admin/lexicon/detections"]["post"]["responses"]["503"].is_object());
        for (method, path, request_schema) in [
            (
                "post",
                "/api/v1/admin/lexicon/entries",
                "CreateAdminWordV3Input",
            ),
            (
                "post",
                "/api/v1/admin/lexicon/entries/{id}/steps/forms/impact",
                "PreviewFormsImpactInputV3",
            ),
            (
                "put",
                "/api/v1/admin/lexicon/entries/{id}/steps/forms",
                "SaveFormsStepInputV3",
            ),
            (
                "put",
                "/api/v1/admin/lexicon/entries/{id}/steps/meanings",
                "SaveMeaningsStepInputV3",
            ),
            (
                "post",
                "/api/v1/admin/lexicon/entries/{id}/validate",
                "ValidateAdminWordV3Input",
            ),
            (
                "post",
                "/api/v1/admin/lexicon/entries/{id}/publications",
                "PublishAdminWordV3Input",
            ),
            (
                "post",
                "/api/v1/admin/lexicon/entries/{id}/publications/{publication_id}/rollback",
                "RollbackPublicationV3Input",
            ),
        ] {
            assert_eq!(
                paths[path][method]["requestBody"]["content"]["application/json"]["schema"]["$ref"],
                format!("#/components/schemas/{request_schema}"),
                "{method} {path} 应引用版本化请求"
            );
        }
        for schema in [
            "PreviewFormsImpactInputV3",
            "SaveFormsStepInputV3",
            "SaveMeaningsStepInputV3",
            "ValidateAdminWordV3Input",
            "PublishAdminWordV3Input",
            "RollbackPublicationV3Input",
        ] {
            assert_eq!(
                schemas[schema]["properties"]["schema_version"]["enum"],
                serde_json::json!([3]),
                "{schema} 必须要求 literal schema_version=3"
            );
        }

        let retired = &paths["/api/v1/admin/lexicon/entries"]["post"]["responses"];
        assert!(retired.get("201").is_none());
        assert_eq!(
            retired["410"]["content"]["application/problem+json"]["schema"]["$ref"],
            "#/components/schemas/ProblemDetails"
        );
        for (method, path, status, response_schema) in [
            (
                "get",
                "/api/v1/admin/lexicon/entries/{id}",
                "200",
                "AdminWordDraftV3Envelope",
            ),
            (
                "post",
                "/api/v1/admin/lexicon/entries/{id}/archive",
                "200",
                "AdminWordV3Envelope",
            ),
            (
                "post",
                "/api/v1/admin/lexicon/entries/{id}/restore",
                "200",
                "AdminWordV3Envelope",
            ),
            (
                "post",
                "/api/v1/admin/lexicon/entries/archive-batch",
                "200",
                "EntryLifecycleBatchResponse",
            ),
            (
                "post",
                "/api/v1/admin/lexicon/entries/restore-batch",
                "200",
                "EntryLifecycleBatchResponse",
            ),
            (
                "get",
                "/api/v1/admin/lexicon/surface-match-snapshots/{snapshot_id}",
                "200",
                "SurfaceMatchPageV3",
            ),
            (
                "get",
                "/api/v1/admin/lexicon/entries/{id}/inbound-references",
                "200",
                "InboundReferencesV3",
            ),
        ] {
            assert_eq!(
                paths[path][method]["responses"][status]["content"]["application/json"]["schema"]["$ref"],
                format!("#/components/schemas/{response_schema}"),
                "{method} {path} 应返回可判别版本"
            );
        }
        assert_eq!(
            schemas["AdminWordListResponse"]["properties"]["words"]["items"]["$ref"],
            "#/components/schemas/AdminWordListItemV3"
        );
        let list_item = &schemas["AdminWordListItemV3"];
        assert_eq!(list_item["properties"]["name_variants"]["type"], "array");
        assert!(
            !list_item["required"]
                .as_array()
                .unwrap()
                .contains(&serde_json::json!("name_variants"))
        );
        assert_eq!(schemas["EntryNameVariantV3"]["additionalProperties"], false);
        assert_eq!(
            schemas["EntryNameVariantV3"]["required"],
            serde_json::json!(["text", "dialects"])
        );
        assert!(
            paths["/api/v1/admin/lexicon/entries"]["get"]["parameters"]
                .as_array()
                .unwrap()
                .iter()
                .any(|parameter| parameter["name"] == "include_name_variants"
                    && parameter["required"] == false)
        );
        assert_eq!(list_item["properties"]["updated_by_name"]["type"], "string");
        assert_ne!(list_item["properties"]["updated_by_name"]["nullable"], true);
        assert!(
            !list_item["required"]
                .as_array()
                .unwrap()
                .contains(&serde_json::json!("updated_by_name")),
            "updated_by_name 允许旧后端响应缺少字段，但有值时必须是字符串"
        );
        assert_eq!(
            schemas["RelatedSearchV2Response"]["properties"]["results"]["items"]["$ref"],
            "#/components/schemas/RelatedWordResultV3"
        );
        assert_eq!(
            schemas["AdminWordPublicationV3"]["properties"]["schema_version"]["enum"],
            serde_json::json!([3])
        );
        for (path, schema) in [
            (
                "/api/v1/admin/lexicon/entries/{id}/publications",
                "AdminWordPublicationListResponse",
            ),
            (
                "/api/v1/admin/lexicon/entries/{id}/publications/{publication_id}",
                "AdminWordPublicationEnvelope",
            ),
        ] {
            assert_eq!(
                paths[path]["get"]["responses"]["200"]["content"]["application/json"]["schema"]["$ref"],
                format!("#/components/schemas/{schema}")
            );
            assert_eq!(
                paths[path]["get"]["responses"]["422"]["content"]["application/problem+json"]["schema"]
                    ["$ref"],
                "#/components/schemas/ProblemDetails"
            );
        }
        for schema in ["FormsImpactResponseV3", "DraftValidationResponseV3"] {
            assert_eq!(
                schemas[schema]["properties"]["schema_version"]["enum"],
                serde_json::json!([3]),
                "{schema} 必须声明 literal schema_version=3"
            );
        }

        for path in [
            "/api/v1/admin/lexicon/entries/{id}/publications",
            "/api/v1/admin/lexicon/entries/{id}/publications/{publication_id}/rollback",
        ] {
            let parameters = paths[path]["post"]["parameters"]
                .as_array()
                .expect("命令应声明参数");
            assert!(parameters.iter().any(|parameter| {
                parameter["name"] == "Idempotency-Key"
                    && parameter["in"] == "header"
                    && parameter["required"] == true
            }));
        }

        for field in [
            "form_group_id",
            "membership_id",
            "form_id",
            "variant_id",
            "pronunciation_id",
        ] {
            assert!(schemas["DraftNodeLocation"]["properties"][field].is_object());
        }
        for code in [
            "unsupported_schema_version",
            "stable_node_id_changed",
            "form_reference_conflict",
            "inbound_reference_conflict",
            "smart_lexicon_v3_storage_unavailable",
            "smart_lexicon_v3_detection_unavailable",
        ] {
            assert!(
                schemas["ErrorCode"]["enum"]
                    .as_array()
                    .is_some_and(|codes| codes.iter().any(|value| value == code)),
                "ErrorCode 应冻结 {code}"
            );
        }
        for (path, status) in [
            ("/api/v1/admin/lexicon/entries", "410"),
            ("/api/v1/admin/lexicon/entries/{id}/publications", "409"),
            (
                "/api/v1/admin/lexicon/entries/{id}/publications/{publication_id}/rollback",
                "409",
            ),
        ] {
            assert_eq!(
                paths[path]["post"]["responses"][status]["content"]["application/problem+json"]["schema"]
                    ["$ref"],
                "#/components/schemas/ProblemDetails"
            );
        }
        for (method, path) in [
            (
                "post",
                "/api/v1/admin/lexicon/entries/{id}/steps/forms/impact",
            ),
            ("put", "/api/v1/admin/lexicon/entries/{id}/steps/forms"),
        ] {
            let conflict = &paths[path][method]["responses"]["409"];
            assert_eq!(
                conflict["content"]["application/problem+json"]["schema"]["$ref"],
                "#/components/schemas/ProblemDetails"
            );
            let description = conflict["description"].as_str().unwrap();
            assert!(description.contains("stable_node_id_changed"));
            assert!(description.contains("inbound_reference_conflict"));
        }

        for root in [
            // Writable V3 request closure, including bounded RichText aliases.
            "DetectLexiconSurfaceV3Input",
            "CreateAdminWordV3Input",
            "PreviewFormsImpactInputV3",
            "SaveFormsStepInputV3",
            "SaveMeaningsStepInputV3",
            "ValidateAdminWordV3Input",
            "PublishAdminWordV3Input",
            "RollbackPublicationV3Input",
            // Representative success/read roots cover aggregate, list, related-search,
            // detection evidence, publication and surface snapshots.
            "DetectLexiconSurfaceResponseV3",
            "AdminWordV3",
            "AdminWordDraftV3Envelope",
            "AdminWordListPage",
            "RelatedWordResultV3",
            "FormsImpactResponseV3",
            "DraftValidationResponseV3",
            "AdminWordPublicationV3",
            "SurfaceMatchPageV3",
            // Every V3 operation error is the same RFC 9457 typed root.
            "ProblemDetails",
        ] {
            assert_ref_aware_strict_graph(schemas.as_object().unwrap(), root);
        }
    }
}
