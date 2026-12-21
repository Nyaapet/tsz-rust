use super::*;

// --- creation ---

#[utoipa::path(
    post,
    path = "/api/v1/admin/lexicon/detections",
    tag = "admin-lexicon",
    security(("bearer_auth" = [])),
    request_body = DetectLexiconSurfaceV3Input,
    responses(
        (status = 200, description = "form surface 检测结果", body = DetectLexiconSurfaceResponseV3),
        (status = 400, description = "词头非法"),
        (status = 401, description = "管理员身份无效"),
        (status = 403, description = "账号已禁用或必须先改密"),
        (status = 422, description = "语言不受支持、请求结构非法或 schema_version 不是 3"),
        (status = 503, description = "检测上下文存储不可用，或 V3 surface projection 能力尚未实现")
    )
)]
pub async fn detect(
    State(state): State<AppState>,
    auth: AdminAuth,
    ApiJson(input): ApiJson<Value>,
) -> Result<impl IntoResponse, AppError> {
    let admin = require_active_admin(&state, &auth).await?;
    v3_contract::require_schema_version_3(&input)?;
    let input: DetectLexiconSurfaceV3Input = v3_contract::decode_request(input)?;
    if !state.smart_lexicon_v3_flags.projection {
        return Err(v3_detection_unavailable());
    }
    let response = service(&state)
        .detect_v3(admin.id, input)
        .await
        .map_err(map_error)?;
    Ok((StatusCode::OK, Json(response)))
}

#[utoipa::path(post,path="/api/v1/admin/lexicon/entries",tag="admin-lexicon",security(("bearer_auth"=[])), request_body=CreateAdminWordV3Input,
    responses((status=401,description="需要管理员登录"),(status=403,description="需要创建权限"),(status=410,description="旧版词库已停止新增，请使用新版智能词库")))]
pub async fn create(
    State(state): State<AppState>,
    auth: AdminAuth,
) -> Result<StatusCode, AppError> {
    require_active_admin(&state, &auth).await?;
    Err(AppError::gone(
        ErrorCode::CapabilityUnavailable,
        "旧版词库已停止新增，请使用新版智能词库",
    ))
}

// --- editor ---

#[utoipa::path(
    post,
    path = "/api/v1/admin/lexicon/entries/{id}/steps/forms/impact",
    tag = "admin-lexicon",
    security(("bearer_auth" = [])),
    params(EntryPath, ("X-TSZ-Form-Contents" = Option<String>, Header, description = "v1 要求 content 为 shared_v1 结构，与保存使用同一内容。", example = "v1"), ("X-TSZ-Form-Content-Reassignment" = Option<String>, Header, description = "v1 声明客户端支持共享内容替换，与保存使用同一能力头。", example = "v1"), ("X-TSZ-Multiple-Spellings" = Option<String>, Header, description = "v1 支持独立英美拼写列表，与保存使用同一能力头。", example = "v1")),
    request_body = PreviewFormsImpactInputV3,
    responses(
        (status = 200, description = "词形 surface warning、下游影响与独立确认 token", body = FormsImpactResponseV3),
        (status = 401, description = "管理员身份无效"),
        (status = 403, description = "账号已禁用或必须先改密"),
        (status = 404, description = "词条不存在"),
        (status = 409, description = "revision、stable_node_id_changed、inbound_reference_conflict、surface warning 或策略冲突"),
        (status = 413, description = "请求体超过 8,192,000 字节"),
        (status = 422, description = "词形结构非法或 schema_version 不是 3"),
        (status = 503, description = "确认 token 或 V3 存储能力不可用")
    )
)]
pub async fn preview_forms_impact(
    State(state): State<AppState>,
    auth: AdminAuth,
    headers: HeaderMap,
    ApiPath(path): ApiPath<EntryPath>,
    ApiJson(input): ApiJson<Value>,
) -> Result<impl IntoResponse, AppError> {
    let admin = require_active_admin(&state, &auth).await?;
    v3_contract::require_schema_version_3(&input)?;
    crate::lexicon::shared_forms::require_request_capability(&headers, &input)?;
    let input: PreviewFormsImpactInputV3 = v3_contract::decode_v3_forms_request(input)?;
    v3_contract::require_positive_revision("base_revision", input.base_revision)?;
    let issues = v3_contract::validate_forms(&input.content, StepSaveIntent::Save);
    if !issues.is_empty() {
        return Err(v3_contract::contract_validation_error(&issues));
    }
    if !state.smart_lexicon_v3_flags.edit || !state.smart_lexicon_v3_flags.projection {
        return Err(v3_storage_unavailable());
    }
    let response = service(&state)
        .preview_forms_impact_v3(
            admin.id,
            path.id,
            input,
            state.smart_lexicon_v3_flags.projection,
        )
        .await
        .map_err(map_error)?;
    Ok((StatusCode::OK, Json(response)))
}

#[utoipa::path(
    put,
    path = "/api/v1/admin/lexicon/entries/{id}/steps/forms",
    tag = "admin-lexicon",
    security(("bearer_auth" = [])),
    params(("x-tsz-next-pre-a1"=Option<String>,Header,description="v1 required to edit or restore Pre-A1 material."),EntryPath, ("X-TSZ-Spelling-Markup" = Option<String>, Header, description = "v1 返回拼写标注；缺省或未知值返回旧客户端兼容视图，不改变存储与幂等命令。", example = "v1"), ("X-TSZ-Spelling-Speech" = Option<String>, Header, description = "v1 返回独立拼写试听配置；缺省或未知值省略该字段，不改变存储。", example = "v1"), ("X-TSZ-Spelling-Accent-Content" = Option<String>, Header, description = "v1 返回 spelling_speech.content_by_accent；缺省时返回旧客户端兼容视图。", example = "v1"), ("X-TSZ-Phoneme-Speech" = Option<String>, Header, description = "v1 返回各口音 IPA/UPS 独立停顿与音色配置；缺省或未知值省略配置，不改变存储。", example = "v1"), ("X-TSZ-Reading-Spelling-Speech" = Option<String>, Header, description = "v1 返回逐读法和口音的拼写配音及对应能力；省略时兼容旧客户端。", example = "v1"), ("X-TSZ-Voice-Models" = Option<String>, Header, description = "v1 支持已验证模型；旧读取隐藏模型配置并保护旧写"), ("X-TSZ-Voice-Versions" = Option<String>, Header, description = "v1 返回命名版本；v2 另返回正式音频引用。与 X-TSZ-Voice-Locales:v1 组合支持原生英语地区及补充音频；旧客户端读取兼容视图并拒绝有损保存。 v5 为旧整份多选推荐模型；v6 使用逐侧继承/独立、推荐来源数组、发音来源及归属；旧客户端读取兼容视图并保护旧写。", example = "v1"), ("X-TSZ-Sentence-Formatting" = Option<String>, Header, description = "v1 返回完整句子格式；缺省或未知值隐藏新增格式，并拒绝可能覆盖已有格式的旧保存。", example = "v1"), ("X-TSZ-Form-Contents" = Option<String>, Header, description = "v1 使用 shared_v1 共享内容及绑定协议；无法无损展开时旧客户端收到 409 form_contents_client_upgrade_required。", example = "v1"), ("X-TSZ-Form-Content-Reassignment" = Option<String>, Header, description = "v1 且共享内容已启用时返回 form_content_reassignment 能力；缺省或未知值省略该字段，兼容旧页面。", example = "v1"), ("X-TSZ-Multiple-Spellings" = Option<String>, Header, description = "v1 支持英美独立有序拼写列表并返回 multiple_form_spellings 能力；含多条格式的读取及写入要求此请求头。", example = "v1")),
    request_body = SaveFormsStepInputV3,
    responses(
        (status = 200, description = "保存或完成词形与发音步骤", body = AdminWordV3Envelope),
        (status = 401, description = "管理员身份无效"),
        (status = 403, description = "账号已禁用、必须先改密，或非超管操作他人的未发布草稿"),
        (status = 404, description = "词条不存在"),
        (status = 409, description = "revision、stable_node_id_changed、inbound_reference_conflict（meta.inbound_references 列出被破坏的引用）、surface warning、策略或下游确认冲突"),
        (status = 410, description = "surface 确认 snapshot 已过期"),
        (status = 413, description = "请求体超过 8,192,000 字节"),
        (status = 422, description = "词形校验失败或 schema_version 不是 3"),
        (status = 503, description = "确认 token 或 V3 存储能力不可用")
    )
)]
pub async fn save_forms(
    State(state): State<AppState>,
    auth: AdminAuth,
    headers: HeaderMap,
    Extension(request_id): Extension<RequestId>,
    ApiPath(path): ApiPath<EntryPath>,
    ApiJson(input): ApiJson<Value>,
) -> Result<impl IntoResponse, AppError> {
    let admin = require_active_admin(&state, &auth).await?;
    v3_contract::require_schema_version_3(&input)?;
    crate::lexicon::shared_forms::require_request_capability(&headers, &input)?;
    let input: SaveFormsStepInputV3 = v3_contract::decode_v3_forms_request(input)?;
    v3_contract::require_positive_revision("base_revision", input.base_revision)?;
    let issues = v3_contract::validate_forms(&input.content, input.intent);
    if !issues.is_empty() {
        return Err(v3_contract::contract_validation_error(&issues));
    }
    if !state.smart_lexicon_v3_flags.edit || !state.smart_lexicon_v3_flags.projection {
        return Err(v3_storage_unavailable());
    }
    let mut response = service(&state)
        .with_form_contents_support(crate::lexicon::shared_forms::supported(&headers))
        .with_multiple_spellings_support(
            headers
                .get("x-tsz-multiple-spellings")
                .is_some_and(|value| value == "v1"),
        )
        .with_sentence_formatting_support(crate::lexicon::sentence_formatting::supported(&headers))
        .with_voice_versions_support(crate::lexicon::voice_versions::supported(&headers))
        .with_dubbing_support(crate::lexicon::voice_versions::dubbing_supported(&headers))
        .with_voice_pool_support(crate::lexicon::voice_versions::pool_supported(&headers))
        .with_multi_recommendations_support(
            crate::lexicon::voice_versions::multi_recommendations_supported(&headers),
        )
        .with_voice_models_support(crate::lexicon::voice_versions::models_supported(&headers))
        .with_extended_voice_locales_support(crate::lexicon::voice_versions::extended_supported(
            &headers,
        ))
        .with_generated_audio_support(crate::lexicon::voice_versions::generated_supported(
            &headers,
        ))
        .with_pre_a1_support(crate::cefr::supports_pre_a1(&headers))
        .save_forms_v3(
            admin.id,
            request_id.as_uuid(),
            path.id,
            input,
            state.smart_lexicon_v3_flags.projection,
            admin.is_super_admin(),
        )
        .await
        .map_err(map_error)?;
    apply_capability_flags(
        &mut response.word.capabilities,
        state.smart_lexicon_v3_flags,
    );
    project_spelling_markup(&headers, &mut response.word.forms);
    spelling_markup_response(&headers, StatusCode::OK, response)
}

#[utoipa::path(
    put,
    path = "/api/v1/admin/lexicon/entries/{id}/audio",
    tag = "admin-lexicon",
    security(("bearer_auth" = [])),
    params(EntryPath, ("X-TSZ-Spelling-Markup" = String, Header, description = "必须为 v1。", example = "v1"), ("X-TSZ-Spelling-Speech" = String, Header, description = "必须为 v1。", example = "v1"), ("X-TSZ-Spelling-Accent-Content" = Option<String>, Header, description = "v1 返回 spelling_speech.content_by_accent；缺省时返回旧客户端兼容视图。", example = "v1"), ("X-TSZ-Phoneme-Speech" = String, Header, description = "必须为 v1。", example = "v1"), ("X-TSZ-Reading-Spelling-Speech" = Option<String>, Header, description = "v1 返回逐读法和口音的拼写配音及对应能力；省略时兼容旧客户端。", example = "v1"), ("X-TSZ-Voice-Models" = String, Header, description = "必须为 v1。", example = "v1"), ("X-TSZ-Voice-Versions" = String, Header, description = "必须为 v6。", example = "v6"), ("X-TSZ-Voice-Locales" = String, Header, description = "必须为 v1。", example = "v1"), ("X-TSZ-Sentence-Formatting" = String, Header, description = "必须为 v1。", example = "v1"), ("X-TSZ-Form-Contents" = String, Header, description = "必须为 v1。", example = "v1"), ("X-TSZ-Form-Content-Reassignment" = String, Header, description = "必须为 v1。", example = "v1"), ("X-TSZ-Multiple-Spellings" = String, Header, description = "必须为 v1。", example = "v1")),
    request_body = UpdateEntryAudioInputV3,
    responses(
        (status = 200, description = "保存正式配音资产与音色配置", body = AdminWordV3Envelope),
        (status = 401, description = "管理员身份无效"),
        (status = 403, description = "账号已禁用或无词条编辑权限"),
        (status = 404, description = "词条不存在"),
        (status = 409, description = "revision 或非音频字段已变化"),
        (status = 422, description = "请求结构或音频资产无效")
    )
)]
pub async fn update_audio(
    State(state): State<AppState>,
    auth: AdminAuth,
    headers: HeaderMap,
    Extension(request_id): Extension<RequestId>,
    ApiPath(path): ApiPath<EntryPath>,
    ApiJson(input): ApiJson<Value>,
) -> Result<impl IntoResponse, AppError> {
    let admin = require_active_admin(&state, &auth).await?;
    require_audio_update_capabilities(&headers)?;
    v3_contract::require_schema_version_3(&input)?;
    let input: UpdateEntryAudioInputV3 = v3_contract::decode_request(input)?;
    v3_contract::require_positive_revision("base_revision", input.base_revision)?;
    if !state.smart_lexicon_v3_flags.edit || !state.smart_lexicon_v3_flags.projection {
        return Err(v3_storage_unavailable());
    }
    service(&state)
        .update_audio_v3(admin.id, request_id.as_uuid(), path.id, input)
        .await
        .map_err(map_error)?;
    let mut response = AdminWordV3Envelope {
        word: service(&state)
            .with_form_contents_support(crate::lexicon::shared_forms::supported(&headers))
            .with_multiple_spellings_support(
                headers
                    .get("x-tsz-multiple-spellings")
                    .is_some_and(|value| value == "v1"),
            )
            .with_sentence_formatting_support(crate::lexicon::sentence_formatting::supported(
                &headers,
            ))
            .with_voice_versions_support(crate::lexicon::voice_versions::supported(&headers))
            .with_dubbing_support(crate::lexicon::voice_versions::dubbing_supported(&headers))
            .with_voice_pool_support(crate::lexicon::voice_versions::pool_supported(&headers))
            .with_multi_recommendations_support(
                crate::lexicon::voice_versions::multi_recommendations_supported(&headers),
            )
            .with_voice_models_support(crate::lexicon::voice_versions::models_supported(&headers))
            .with_extended_voice_locales_support(
                crate::lexicon::voice_versions::extended_supported(&headers),
            )
            .with_generated_audio_support(crate::lexicon::voice_versions::generated_supported(
                &headers,
            ))
            .get_v3(path.id)
            .await
            .map_err(map_error)?,
    };
    apply_capability_flags(
        &mut response.word.capabilities,
        state.smart_lexicon_v3_flags,
    );
    project_spelling_markup(&headers, &mut response.word.forms);
    spelling_markup_response(&headers, StatusCode::OK, response)
}

fn require_audio_update_capabilities(headers: &HeaderMap) -> Result<(), AppError> {
    let required = [
        ("x-tsz-form-contents", "v1"),
        ("x-tsz-form-content-reassignment", "v1"),
        ("x-tsz-multiple-spellings", "v1"),
        ("x-tsz-phoneme-speech", "v1"),
        ("x-tsz-sentence-formatting", "v1"),
        ("x-tsz-spelling-markup", "v1"),
        ("x-tsz-spelling-speech", "v1"),
        ("x-tsz-voice-locales", "v1"),
        ("x-tsz-voice-models", "v1"),
        ("x-tsz-voice-versions", "v6"),
    ];
    if required
        .iter()
        .any(|(name, value)| !headers.get(*name).is_some_and(|actual| actual == *value))
    {
        return Err(crate::lexicon::shared_forms::upgrade_error());
    }
    Ok(())
}

#[utoipa::path(
    put,
    path = "/api/v1/admin/lexicon/entries/{id}/steps/meanings",
    tag = "admin-lexicon",
    security(("bearer_auth" = [])),
    params(("x-tsz-next-pre-a1"=Option<String>,Header,description="v1 required for writing or replacing Pre-A1 material."),EntryPath, ("X-TSZ-Spelling-Markup" = Option<String>, Header, description = "v1 返回拼写标注；缺省或未知值返回旧客户端兼容视图，不改变存储与幂等命令。", example = "v1"), ("X-TSZ-Spelling-Speech" = Option<String>, Header, description = "v1 返回独立拼写试听配置；缺省或未知值省略该字段，不改变存储。", example = "v1"), ("X-TSZ-Spelling-Accent-Content" = Option<String>, Header, description = "v1 返回 spelling_speech.content_by_accent；缺省时返回旧客户端兼容视图。", example = "v1"), ("X-TSZ-Phoneme-Speech" = Option<String>, Header, description = "v1 返回各口音 IPA/UPS 独立停顿与音色配置；缺省或未知值省略配置，不改变存储。", example = "v1"), ("X-TSZ-Reading-Spelling-Speech" = Option<String>, Header, description = "v1 返回逐读法和口音的拼写配音及对应能力；省略时兼容旧客户端。", example = "v1"), ("X-TSZ-Voice-Models" = Option<String>, Header, description = "v1 支持已验证模型；旧读取隐藏模型配置并保护旧写"), ("X-TSZ-Voice-Versions" = Option<String>, Header, description = "v1 返回命名版本；v2 另返回正式音频引用。与 X-TSZ-Voice-Locales:v1 组合支持原生英语地区及补充音频；旧客户端读取兼容视图并拒绝有损保存。 v5 为旧整份多选推荐模型；v6 使用逐侧继承/独立、推荐来源数组、发音来源及归属；旧客户端读取兼容视图并保护旧写。", example = "v1"), ("X-TSZ-Sentence-Formatting" = Option<String>, Header, description = "v1 返回完整句子格式；缺省或未知值隐藏新增格式，并拒绝可能覆盖已有格式的旧保存。", example = "v1"), ("X-TSZ-Form-Contents" = Option<String>, Header, description = "v1 使用 shared_v1 共享内容及绑定协议；无法无损展开时旧客户端收到 409 form_contents_client_upgrade_required。", example = "v1"), ("X-TSZ-Form-Content-Reassignment" = Option<String>, Header, description = "v1 且共享内容已启用时返回 form_content_reassignment 能力；缺省或未知值省略该字段，兼容旧页面。", example = "v1"), ("X-TSZ-Multiple-Spellings" = Option<String>, Header, description = "v1 支持英美独立有序拼写列表并返回 multiple_form_spellings 能力；含多条格式的读取及写入要求此请求头。", example = "v1")),
    request_body = SaveMeaningsStepInputV3,
    responses(
        (status = 200, description = "保存或完成词义与例句步骤", body = AdminWordV3Envelope),
        (status = 401, description = "管理员身份无效"),
        (status = 403, description = "账号已禁用、必须先改密，或非超管操作他人的未发布草稿"),
        (status = 404, description = "词条不存在"),
        (status = 409, description = "revision、inbound_reference_conflict 或步骤可达性冲突"),
        (status = 413, description = "请求体超过 8,192,000 字节"),
        (status = 422, description = "词义校验失败或 schema_version 不是 3"),
        (status = 503, description = "V3 存储能力不可用")
    )
)]
pub async fn save_meanings(
    State(state): State<AppState>,
    auth: AdminAuth,
    headers: HeaderMap,
    Extension(request_id): Extension<RequestId>,
    ApiPath(path): ApiPath<EntryPath>,
    ApiJson(input): ApiJson<Value>,
) -> Result<impl IntoResponse, AppError> {
    let admin = require_active_admin(&state, &auth).await?;
    v3_contract::require_schema_version_3(&input)?;
    let input: SaveMeaningsStepInputV3 = v3_contract::decode_v3_meanings_request(input)?;
    v3_contract::require_positive_revision("base_revision", input.base_revision)?;
    let issues = v3_contract::validate_meanings(&input.content, input.intent);
    if !issues.is_empty() {
        return Err(v3_contract::contract_validation_error(&issues));
    }
    if !state.smart_lexicon_v3_flags.edit || !state.smart_lexicon_v3_flags.projection {
        return Err(v3_storage_unavailable());
    }
    let mut response = service(&state)
        .with_form_contents_support(crate::lexicon::shared_forms::supported(&headers))
        .with_multiple_spellings_support(
            headers
                .get("x-tsz-multiple-spellings")
                .is_some_and(|value| value == "v1"),
        )
        .with_sentence_formatting_support(crate::lexicon::sentence_formatting::supported(&headers))
        .with_voice_versions_support(crate::lexicon::voice_versions::supported(&headers))
        .with_dubbing_support(crate::lexicon::voice_versions::dubbing_supported(&headers))
        .with_voice_pool_support(crate::lexicon::voice_versions::pool_supported(&headers))
        .with_multi_recommendations_support(
            crate::lexicon::voice_versions::multi_recommendations_supported(&headers),
        )
        .with_voice_models_support(crate::lexicon::voice_versions::models_supported(&headers))
        .with_extended_voice_locales_support(crate::lexicon::voice_versions::extended_supported(
            &headers,
        ))
        .with_generated_audio_support(crate::lexicon::voice_versions::generated_supported(
            &headers,
        ))
        .with_pre_a1_support(crate::cefr::supports_pre_a1(&headers))
        .save_meanings_v3(
            admin.id,
            request_id.as_uuid(),
            path.id,
            input,
            admin.is_super_admin(),
        )
        .await
        .map_err(map_error)?;
    apply_capability_flags(
        &mut response.word.capabilities,
        state.smart_lexicon_v3_flags,
    );
    project_spelling_markup(&headers, &mut response.word.forms);
    spelling_markup_response(&headers, StatusCode::OK, response)
}

#[utoipa::path(
    post,
    path = "/api/v1/admin/lexicon/entries/{id}/validate",
    tag = "admin-lexicon",
    security(("bearer_auth" = [])),
    params(EntryPath),
    request_body = ValidateAdminWordV3Input,
    responses(
        (status = 200, description = "指定 revision 的发布完整性校验", body = DraftValidationResponseV3),
        (status = 401, description = "管理员身份无效"),
        (status = 403, description = "账号已禁用或必须先改密"),
        (status = 404, description = "词条不存在"),
        (status = 409, description = "revision 冲突"),
        (status = 422, description = "schema_version 不是 3"),
        (status = 503, description = "V3 存储能力不可用")
    )
)]
pub async fn validate(
    State(state): State<AppState>,
    auth: AdminAuth,
    ApiPath(path): ApiPath<EntryPath>,
    ApiJson(input): ApiJson<Value>,
) -> Result<impl IntoResponse, AppError> {
    require_active_admin(&state, &auth).await?;
    v3_contract::require_schema_version_3(&input)?;
    let input: ValidateAdminWordV3Input = v3_contract::decode_request(input)?;
    v3_contract::require_positive_revision("base_revision", input.base_revision)?;
    if !state.smart_lexicon_v3_flags.read {
        return Err(v3_storage_unavailable());
    }
    let mut response = service(&state)
        .validate_v3(auth.subject, path.id, input)
        .await
        .map_err(map_error)?;
    if let Some(locale) = crate::i18n::output::current_locale() {
        for issue in &mut response.issues {
            crate::i18n::errors::localize_issue(issue, locale);
        }
    }
    Ok((StatusCode::OK, Json(response)))
}

#[utoipa::path(
    post,
    path = "/api/v1/admin/lexicon/entries/{id}/publications",
    tag = "admin-lexicon",
    security(("bearer_auth" = [])),
    params(EntryPath,
        ("Idempotency-Key" = Uuid, Header, description = "发布命令幂等键（UUID）"), ("X-TSZ-Spelling-Markup" = Option<String>, Header, description = "v1 返回拼写标注；缺省或未知值返回旧客户端兼容视图，不改变存储与幂等命令。", example = "v1"), ("X-TSZ-Spelling-Speech" = Option<String>, Header, description = "v1 返回独立拼写试听配置；缺省或未知值省略该字段，不改变存储。", example = "v1"), ("X-TSZ-Spelling-Accent-Content" = Option<String>, Header, description = "v1 返回 spelling_speech.content_by_accent；缺省时返回旧客户端兼容视图。", example = "v1"), ("X-TSZ-Phoneme-Speech" = Option<String>, Header, description = "v1 返回各口音 IPA/UPS 独立停顿与音色配置；缺省或未知值省略配置，不改变存储。", example = "v1"), ("X-TSZ-Reading-Spelling-Speech" = Option<String>, Header, description = "v1 返回逐读法和口音的拼写配音及对应能力；省略时兼容旧客户端。", example = "v1"), ("X-TSZ-Voice-Models" = Option<String>, Header, description = "v1 支持已验证模型；旧读取隐藏模型配置并保护旧写"), ("X-TSZ-Voice-Versions" = Option<String>, Header, description = "v1 返回命名版本；v2 另返回正式音频引用。与 X-TSZ-Voice-Locales:v1 组合支持原生英语地区及补充音频；旧客户端读取兼容视图并拒绝有损保存。 v5 为旧整份多选推荐模型；v6 使用逐侧继承/独立、推荐来源数组、发音来源及归属；旧客户端读取兼容视图并保护旧写。", example = "v1"), ("X-TSZ-Sentence-Formatting" = Option<String>, Header, description = "v1 返回完整句子格式；缺省或未知值隐藏新增格式，并拒绝可能覆盖已有格式的旧保存。", example = "v1"), ("X-TSZ-Form-Contents" = Option<String>, Header, description = "v1 使用 shared_v1 共享内容及绑定协议；无法无损展开时旧客户端收到 409 form_contents_client_upgrade_required。", example = "v1"), ("X-TSZ-Form-Content-Reassignment" = Option<String>, Header, description = "v1 且共享内容已启用时返回 form_content_reassignment 能力；缺省或未知值省略该字段，兼容旧页面。", example = "v1"), ("X-TSZ-Multiple-Spellings" = Option<String>, Header, description = "v1 支持英美独立有序拼写列表并返回 multiple_form_spellings 能力；含多条格式的读取及写入要求此请求头。", example = "v1")),
    request_body = PublishAdminWordV3Input,
    responses(
        (status = 201, description = "发布不可变词条版本", body = AdminWordV3Envelope),
        (status = 400, description = "缺少或错误的 Idempotency-Key"),
        (status = 401, description = "管理员身份无效"),
        (status = 403, description = "账号已禁用、必须先改密，或非超管操作他人的未发布草稿"),
        (status = 404, description = "词条不存在"),
        (status = 409, description = "revision、surface、policy、visibility 或幂等键冲突"),
        (status = 410, description = "surface 确认 snapshot 已过期"),
        (status = 422, description = "发布完整性校验失败或 schema_version 不是 3"),
        (status = 503, description = "surface 确认服务不可用")
    )
)]
pub async fn publish(
    State(state): State<AppState>,
    auth: AdminAuth,
    Extension(request_id): Extension<RequestId>,
    headers: HeaderMap,
    ApiPath(path): ApiPath<EntryPath>,
    ApiJson(input): ApiJson<Value>,
) -> Result<impl IntoResponse, AppError> {
    let admin = require_active_admin(&state, &auth).await?;
    let idempotency_key = required_idempotency_key(&headers).map_err(idempotency_key_error)?;
    v3_contract::require_schema_version_3(&input)?;
    let input: PublishAdminWordV3Input = v3_contract::decode_request(input)?;
    v3_contract::require_positive_revision("base_revision", input.base_revision)?;
    if !state.smart_lexicon_v3_flags.publish {
        return Err(v3_storage_unavailable());
    }
    if !state.smart_lexicon_v3_flags.projection {
        return Err(v3_storage_unavailable());
    }
    let mut response = service(&state)
        .with_form_contents_support(crate::lexicon::shared_forms::supported(&headers))
        .with_multiple_spellings_support(
            headers
                .get("x-tsz-multiple-spellings")
                .is_some_and(|value| value == "v1"),
        )
        .publish_v3(
            crate::speech::publication_audio::review::Reviewer {
                actor_id: admin.id,
                security_version: auth.security_version,
            },
            request_id.as_uuid(),
            path.id,
            idempotency_key,
            input,
            false,
        )
        .await
        .map_err(map_error)?;
    apply_capability_flags(
        &mut response.word.capabilities,
        state.smart_lexicon_v3_flags,
    );
    project_spelling_markup(&headers, &mut response.word.forms);
    spelling_markup_response(&headers, StatusCode::CREATED, response)
}

#[utoipa::path(
    post,
    path = "/api/v1/admin/lexicon/entries/{id}/publications/{publication_id}/rollback",
    tag = "admin-lexicon",
    security(("bearer_auth" = [])),
    params(PublicationPath,
        ("Idempotency-Key" = Uuid, Header, description = "历史 publication activation 命令幂等键（UUID）"), ("X-TSZ-Spelling-Markup" = Option<String>, Header, description = "v1 返回拼写标注；缺省或未知值返回旧客户端兼容视图，不改变存储与幂等命令。", example = "v1"), ("X-TSZ-Spelling-Speech" = Option<String>, Header, description = "v1 返回独立拼写试听配置；缺省或未知值省略该字段，不改变存储。", example = "v1"), ("X-TSZ-Spelling-Accent-Content" = Option<String>, Header, description = "v1 返回 spelling_speech.content_by_accent；缺省时返回旧客户端兼容视图。", example = "v1"), ("X-TSZ-Phoneme-Speech" = Option<String>, Header, description = "v1 返回各口音 IPA/UPS 独立停顿与音色配置；缺省或未知值省略配置，不改变存储。", example = "v1"), ("X-TSZ-Reading-Spelling-Speech" = Option<String>, Header, description = "v1 返回逐读法和口音的拼写配音及对应能力；省略时兼容旧客户端。", example = "v1"), ("X-TSZ-Voice-Models" = Option<String>, Header, description = "v1 支持已验证模型；旧读取隐藏模型配置并保护旧写"), ("X-TSZ-Voice-Versions" = Option<String>, Header, description = "v1 返回命名版本；v2 另返回正式音频引用。与 X-TSZ-Voice-Locales:v1 组合支持原生英语地区及补充音频；旧客户端读取兼容视图并拒绝有损保存。 v5 为旧整份多选推荐模型；v6 使用逐侧继承/独立、推荐来源数组、发音来源及归属；旧客户端读取兼容视图并保护旧写。", example = "v1"), ("X-TSZ-Sentence-Formatting" = Option<String>, Header, description = "v1 返回完整句子格式；缺省或未知值隐藏新增格式，并拒绝可能覆盖已有格式的旧保存。", example = "v1"), ("X-TSZ-Form-Contents" = Option<String>, Header, description = "v1 使用 shared_v1 共享内容及绑定协议；无法无损展开时旧客户端收到 409 form_contents_client_upgrade_required。", example = "v1"), ("X-TSZ-Form-Content-Reassignment" = Option<String>, Header, description = "v1 且共享内容已启用时返回 form_content_reassignment 能力；缺省或未知值省略该字段，兼容旧页面。", example = "v1"), ("X-TSZ-Multiple-Spellings" = Option<String>, Header, description = "v1 支持英美独立有序拼写列表并返回 multiple_form_spellings 能力；含多条格式的读取及写入要求此请求头。", example = "v1")),
    request_body = RollbackPublicationV3Input,
    responses(
        (status = 201, description = "历史内容已通过当前校验并发布为新版本，草稿保留", body = AdminWordV3Envelope),
        (status = 400, description = "路径、header 或 JSON 非法"),
        (status = 401, description = "管理员身份无效"),
        (status = 403, description = "账号已禁用、必须先改密或词条已归档"),
        (status = 404, description = "词条或 publication 不存在"),
        (status = 409, description = "revision、surface、policy、visibility 或幂等键冲突"),
        (status = 410, description = "surface 确认 snapshot 已过期"),
        (status = 422, description = "revision 取值非法或 schema_version 不是 3"),
        (status = 503, description = "surface 确认服务不可用")
    )
)]
pub async fn rollback_publication(
    State(state): State<AppState>,
    auth: AdminAuth,
    Extension(request_id): Extension<RequestId>,
    headers: HeaderMap,
    ApiPath(path): ApiPath<PublicationPath>,
    ApiJson(input): ApiJson<Value>,
) -> Result<impl IntoResponse, AppError> {
    let admin = require_active_admin(&state, &auth).await?;
    let idempotency_key = required_idempotency_key(&headers).map_err(idempotency_key_error)?;
    v3_contract::require_schema_version_3(&input)?;
    let input: RollbackPublicationV3Input = v3_contract::decode_request(input)?;
    v3_contract::require_positive_revision("base_revision", input.base_revision)?;
    v3_contract::require_positive_revision(
        "base_lifecycle_revision",
        input.base_lifecycle_revision,
    )?;
    if !state.smart_lexicon_v3_flags.publish {
        return Err(v3_storage_unavailable());
    }
    if !state.smart_lexicon_v3_flags.projection {
        return Err(v3_storage_unavailable());
    }
    let mut response = service(&state)
        .with_form_contents_support(crate::lexicon::shared_forms::supported(&headers))
        .with_multiple_spellings_support(
            headers
                .get("x-tsz-multiple-spellings")
                .is_some_and(|value| value == "v1"),
        )
        .rollback_publication_v3(
            admin.id,
            request_id.as_uuid(),
            path.id,
            path.publication_id,
            idempotency_key,
            input,
        )
        .await
        .map_err(map_error)?;
    apply_capability_flags(
        &mut response.word.capabilities,
        state.smart_lexicon_v3_flags,
    );
    project_spelling_markup(&headers, &mut response.word.forms);
    spelling_markup_response(&headers, StatusCode::CREATED, response)
}

#[utoipa::path(
    post,
    path = "/api/v1/admin/lexicon/entries/{id}/publications/{publication_id}/restore-draft",
    tag = "admin-lexicon",
    security(("bearer_auth" = [])),
    params(("x-tsz-next-pre-a1"=Option<String>,Header,description="v1 required to edit or restore Pre-A1 material."),PublicationPath,
        ("Idempotency-Key" = Uuid, Header, description = "历史 publication activation 命令幂等键（UUID）"), ("X-TSZ-Spelling-Markup" = Option<String>, Header, description = "v1 返回拼写标注；缺省或未知值返回旧客户端兼容视图，不改变存储与幂等命令。", example = "v1"), ("X-TSZ-Spelling-Speech" = Option<String>, Header, description = "v1 返回独立拼写试听配置；缺省或未知值省略该字段，不改变存储。", example = "v1"), ("X-TSZ-Spelling-Accent-Content" = Option<String>, Header, description = "v1 返回 spelling_speech.content_by_accent；缺省时返回旧客户端兼容视图。", example = "v1"), ("X-TSZ-Phoneme-Speech" = Option<String>, Header, description = "v1 返回各口音 IPA/UPS 独立停顿与音色配置；缺省或未知值省略配置，不改变存储。", example = "v1"), ("X-TSZ-Reading-Spelling-Speech" = Option<String>, Header, description = "v1 返回逐读法和口音的拼写配音及对应能力；省略时兼容旧客户端。", example = "v1"), ("X-TSZ-Voice-Models" = Option<String>, Header, description = "v1 支持已验证模型；旧读取隐藏模型配置并保护旧写"), ("X-TSZ-Voice-Versions" = Option<String>, Header, description = "v1 返回命名版本；v2 另返回正式音频引用。与 X-TSZ-Voice-Locales:v1 组合支持原生英语地区及补充音频；旧客户端读取兼容视图并拒绝有损保存。 v5 为旧整份多选推荐模型；v6 使用逐侧继承/独立、推荐来源数组、发音来源及归属；旧客户端读取兼容视图并保护旧写。", example = "v1"), ("X-TSZ-Sentence-Formatting" = Option<String>, Header, description = "v1 返回完整句子格式；缺省或未知值隐藏新增格式，并拒绝可能覆盖已有格式的旧保存。", example = "v1"), ("X-TSZ-Form-Contents" = Option<String>, Header, description = "v1 使用 shared_v1 共享内容及绑定协议；无法无损展开时旧客户端收到 409 form_contents_client_upgrade_required。", example = "v1"), ("X-TSZ-Form-Content-Reassignment" = Option<String>, Header, description = "v1 且共享内容已启用时返回 form_content_reassignment 能力；缺省或未知值省略该字段，兼容旧页面。", example = "v1"), ("X-TSZ-Multiple-Spellings" = Option<String>, Header, description = "v1 支持英美独立有序拼写列表并返回 multiple_form_spellings 能力；含多条格式的读取及写入要求此请求头。", example = "v1")),
    request_body = crate::lexicon::dto::RestoreDraftFromPublicationV3Input,
    responses(
        (status = 200, description = "发布历史内容已恢复到草稿，不改变线上版本", body = AdminWordV3Envelope),
        (status = 400, description = "路径、header 或 JSON 非法"),
        (status = 401, description = "管理员身份无效"),
        (status = 403, description = "账号已禁用、必须先改密或词条已归档"),
        (status = 404, description = "词条或 publication 不存在"),
        (status = 409, description = "revision、surface、policy、visibility 或幂等键冲突"),
        (status = 410, description = "surface 确认 snapshot 已过期"),
        (status = 422, description = "revision 取值非法或 schema_version 不是 3"),
        (status = 503, description = "surface 确认服务不可用")
    )
)]
pub async fn restore_draft_from_publication(
    State(state): State<AppState>,
    auth: AdminAuth,
    Extension(request_id): Extension<RequestId>,
    headers: HeaderMap,
    ApiPath(path): ApiPath<PublicationPath>,
    ApiJson(input): ApiJson<Value>,
) -> Result<impl IntoResponse, AppError> {
    let admin = require_active_admin(&state, &auth).await?;
    let idempotency_key = required_idempotency_key(&headers).map_err(idempotency_key_error)?;
    v3_contract::require_schema_version_3(&input)?;
    let input: crate::lexicon::dto::RestoreDraftFromPublicationV3Input =
        v3_contract::decode_request(input)?;
    v3_contract::require_positive_revision("base_revision", input.base_revision)?;
    v3_contract::require_positive_revision(
        "base_lifecycle_revision",
        input.base_lifecycle_revision,
    )?;
    if !state.smart_lexicon_v3_flags.edit {
        return Err(v3_storage_unavailable());
    }
    if !state.smart_lexicon_v3_flags.projection {
        return Err(v3_storage_unavailable());
    }
    let mut response = service(&state)
        .with_form_contents_support(crate::lexicon::shared_forms::supported(&headers))
        .with_multiple_spellings_support(
            headers
                .get("x-tsz-multiple-spellings")
                .is_some_and(|value| value == "v1"),
        )
        .with_sentence_formatting_support(crate::lexicon::sentence_formatting::supported(&headers))
        .with_voice_versions_support(crate::lexicon::voice_versions::supported(&headers))
        .with_dubbing_support(crate::lexicon::voice_versions::dubbing_supported(&headers))
        .with_voice_pool_support(crate::lexicon::voice_versions::pool_supported(&headers))
        .with_multi_recommendations_support(
            crate::lexicon::voice_versions::multi_recommendations_supported(&headers),
        )
        .with_voice_models_support(crate::lexicon::voice_versions::models_supported(&headers))
        .with_extended_voice_locales_support(crate::lexicon::voice_versions::extended_supported(
            &headers,
        ))
        .with_generated_audio_support(crate::lexicon::voice_versions::generated_supported(
            &headers,
        ))
        .with_pre_a1_support(crate::cefr::supports_pre_a1(&headers))
        .restore_draft_from_publication_v3(
            admin.id,
            request_id.as_uuid(),
            path.id,
            path.publication_id,
            idempotency_key,
            input,
        )
        .await
        .map_err(map_error)?;
    apply_capability_flags(
        &mut response.word.capabilities,
        state.smart_lexicon_v3_flags,
    );
    project_spelling_markup(&headers, &mut response.word.forms);
    spelling_markup_response(&headers, StatusCode::OK, response)
}

#[utoipa::path(
    patch, path = "/api/v1/admin/lexicon/entries/{id}/annotation", tag = "admin-lexicon",
    security(("bearer_auth" = [])), params(EntryPath),
    request_body = crate::lexicon::dto::UpdateEntryAnnotationInput,
    responses(
        (status = 200, description = "标注已保存，内容修订不变", body = crate::lexicon::dto::EntryAnnotationResponse),
        (status = 400, description = "标注或修订非法"),
        (status = 401, description = "管理员身份无效"),
        (status = 403, description = "账号不可编辑，或非超管改他人创建的词条"),
        (status = 404, description = "词条不存在"),
        (status = 409, description = "标注组、修订冲突或词条已归档")
    )
)]
pub async fn update_annotation(
    State(state): State<AppState>,
    auth: AdminAuth,
    Extension(request_id): Extension<RequestId>,
    ApiPath(path): ApiPath<EntryPath>,
    ApiJson(input): ApiJson<crate::lexicon::dto::UpdateEntryAnnotationInput>,
) -> Result<impl IntoResponse, AppError> {
    let admin = require_active_admin(&state, &auth).await?;
    let response = service(&state)
        .update_annotation(
            admin.id,
            admin.is_super_admin(),
            request_id.as_uuid(),
            path.id,
            input,
        )
        .await
        .map_err(map_error)?;
    Ok(Json(response))
}

#[utoipa::path(
    post, path = "/api/v1/admin/lexicon/entries/publications/batch", tag = "admin-lexicon",
    security(("bearer_auth" = [])),
    params(("Idempotency-Key" = Uuid, Header, description = "原子批次发布幂等键"), ("X-TSZ-Spelling-Markup" = Option<String>, Header, description = "v1 返回拼写标注；缺省或未知值返回旧客户端兼容视图，不改变存储与幂等命令。", example = "v1"), ("X-TSZ-Spelling-Speech" = Option<String>, Header, description = "v1 返回独立拼写试听配置；缺省或未知值省略该字段，不改变存储。", example = "v1"), ("X-TSZ-Spelling-Accent-Content" = Option<String>, Header, description = "v1 返回 spelling_speech.content_by_accent；缺省时返回旧客户端兼容视图。", example = "v1"), ("X-TSZ-Phoneme-Speech" = Option<String>, Header, description = "v1 返回各口音 IPA/UPS 独立停顿与音色配置；缺省或未知值省略配置，不改变存储。", example = "v1"), ("X-TSZ-Reading-Spelling-Speech" = Option<String>, Header, description = "v1 返回逐读法和口音的拼写配音及对应能力；省略时兼容旧客户端。", example = "v1"), ("X-TSZ-Voice-Models" = Option<String>, Header, description = "v1 支持已验证模型；旧读取隐藏模型配置并保护旧写"), ("X-TSZ-Voice-Versions" = Option<String>, Header, description = "v1 返回命名版本；v2 另返回正式音频引用。与 X-TSZ-Voice-Locales:v1 组合支持原生英语地区及补充音频；旧客户端读取兼容视图并拒绝有损保存。 v5 为旧整份多选推荐模型；v6 使用逐侧继承/独立、推荐来源数组、发音来源及归属；旧客户端读取兼容视图并保护旧写。", example = "v1"), ("X-TSZ-Sentence-Formatting" = Option<String>, Header, description = "v1 返回完整句子格式；缺省或未知值隐藏新增格式，并拒绝可能覆盖已有格式的旧保存。", example = "v1"), ("X-TSZ-Form-Contents" = Option<String>, Header, description = "v1 使用 shared_v1 共享内容及绑定协议；无法无损展开时旧客户端收到 409 form_contents_client_upgrade_required。", example = "v1"), ("X-TSZ-Form-Content-Reassignment" = Option<String>, Header, description = "v1 且共享内容已启用时返回 form_content_reassignment 能力；缺省或未知值省略该字段，兼容旧页面。", example = "v1"), ("X-TSZ-Multiple-Spellings" = Option<String>, Header, description = "v1 支持英美独立有序拼写列表并返回 multiple_form_spellings 能力；含多条格式的读取及写入要求此请求头。", example = "v1")),
    request_body = crate::lexicon::dto::BatchPublicationInputV3,
    responses(
        (status = 201, description = "所选词条全部发布", body = crate::lexicon::dto::BatchPublicationResponseV3),
        (status = 400, description = "选择范围或幂等键非法"),
        (status = 401, description = "未登录"),
        (status = 403, description = "无发布权或包含他人草稿"),
        (status = 404, description = "词条不存在"),
        (status = 409, description = "版本、引用或同名确认冲突，整批回滚"),
        (status = 410, description = "同名确认已过期"),
        (status = 422, description = "内容校验失败，整批回滚"),
        (status = 503, description = "发布不可用")
    )
)]
pub async fn publish_batch(
    State(state): State<AppState>,
    auth: AdminAuth,
    Extension(request_id): Extension<RequestId>,
    headers: HeaderMap,
    ApiJson(input): ApiJson<Value>,
) -> Result<impl IntoResponse, AppError> {
    let admin = require_active_admin(&state, &auth).await?;
    let key = required_idempotency_key(&headers).map_err(idempotency_key_error)?;
    v3_contract::require_schema_version_3(&input)?;
    let input = v3_contract::decode_request(input)?;
    if !state.smart_lexicon_v3_flags.publish || !state.smart_lexicon_v3_flags.projection {
        return Err(v3_storage_unavailable());
    }
    let mut response = service(&state)
        .with_form_contents_support(crate::lexicon::shared_forms::supported(&headers))
        .with_multiple_spellings_support(
            headers
                .get("x-tsz-multiple-spellings")
                .is_some_and(|value| value == "v1"),
        )
        .publish_batch_v3(
            crate::speech::publication_audio::review::Reviewer {
                actor_id: admin.id,
                security_version: auth.security_version,
            },
            request_id.as_uuid(),
            key,
            input,
            false,
        )
        .await
        .map_err(map_error)?;
    for word in &mut response.words {
        apply_capability_flags(&mut word.capabilities, state.smart_lexicon_v3_flags);
        project_spelling_markup(&headers, &mut word.forms);
    }
    spelling_markup_response(&headers, StatusCode::CREATED, response)
}
