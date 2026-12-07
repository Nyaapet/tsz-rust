use super::*;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;

use crate::lexicon::dto::DraftFormsStepContentV3;

#[derive(Debug, Serialize, Deserialize)]
struct RelatedSearchCursor {
    actor_id: Uuid,
    q: String,
    kind: Option<EntryKind>,
    match_mode: RelatedSearchMatchMode,
    exclude_exact: bool,
    include_v3: bool,
    page_size: u32,
    consumed: u64,
    last_kind: Option<EntryKind>,
    last_headword: Option<String>,
    last_status_rank: Option<i16>,
    last_word_id: Option<Uuid>,
}

#[derive(Debug, Serialize, Deserialize)]
struct RelatedSearchCursorEnvelope {
    payload: String,
    signature: String,
}

fn encode_related_search_cursor(cursor: &RelatedSearchCursor, key: &[u8]) -> String {
    let payload = serde_json::to_vec(cursor).expect("cursor serialization cannot fail");
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC accepts every key length");
    mac.update(&payload);
    let envelope = RelatedSearchCursorEnvelope {
        payload: URL_SAFE_NO_PAD.encode(&payload),
        signature: URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes()),
    };
    URL_SAFE_NO_PAD
        .encode(serde_json::to_vec(&envelope).expect("cursor envelope serialization cannot fail"))
}

fn decode_related_search_cursor(encoded: &str, key: &[u8]) -> Result<RelatedSearchCursor, ()> {
    let envelope_bytes = URL_SAFE_NO_PAD.decode(encoded).map_err(|_| ())?;
    let envelope: RelatedSearchCursorEnvelope =
        serde_json::from_slice(&envelope_bytes).map_err(|_| ())?;
    let payload = URL_SAFE_NO_PAD.decode(envelope.payload).map_err(|_| ())?;
    let signature = URL_SAFE_NO_PAD.decode(envelope.signature).map_err(|_| ())?;
    let mut mac = Hmac::<Sha256>::new_from_slice(key).map_err(|_| ())?;
    mac.update(&payload);
    mac.verify_slice(&signature).map_err(|_| ())?;
    serde_json::from_slice(&payload).map_err(|_| ())
}

fn related_search_response(
    v2: bool,
    results: Vec<RelatedWordResultV3>,
    total: u64,
    next_cursor: Option<String>,
) -> RelatedSearchResponse {
    if v2 {
        RelatedSearchResponse::V2(RelatedSearchV2Response {
            results,
            total,
            next_cursor,
        })
    } else {
        RelatedSearchResponse::Legacy(RelatedSearchLegacyResponse { results })
    }
}

fn include_related_v3_match(
    matches: &mut Vec<RelatedWordMatchV3>,
    candidate: RelatedWordMatchV3,
    normalized_q: &str,
    match_mode: RelatedSearchMatchMode,
) -> Result<(), LexiconServiceError> {
    let normalized_spelling = normalize_headword(&candidate.spelling)
        .map_err(surface_projection_error)?
        .key;
    let is_match = match match_mode {
        RelatedSearchMatchMode::Exact => normalized_spelling == normalized_q,
        // 与 SQL 一侧同口径：整条词面相同，或按空格切词后有一个词与关键词相同。
        RelatedSearchMatchMode::Contains => {
            normalized_spelling == normalized_q
                || normalized_spelling
                    .split(' ')
                    .any(|token| token == normalized_q)
        }
    };
    if is_match {
        matches.push(candidate);
    }
    Ok(())
}

fn related_v3_matches(
    forms: &DraftFormsStepContentV3,
    normalized_q: &str,
    match_mode: RelatedSearchMatchMode,
) -> Result<Vec<RelatedWordMatchV3>, LexiconServiceError> {
    let mut matches = Vec::new();
    for pos in &forms.pos {
        for form in &pos.forms {
            for v in form.regional_variants.variants() {
                include_related_v3_match(
                    &mut matches,
                    RelatedWordMatchV3 {
                        pos_id: pos.pos_id,
                        form_id: form.id,
                        variant_id: v.id,
                        form_type: form.form_type.clone(),
                        dialect: v.dialect,
                        spelling: v.spelling.clone(),
                    },
                    normalized_q,
                    match_mode,
                )?;
            }
        }
    }
    Ok(matches)
}

// --- query ---

impl LexiconService {
    pub async fn publication_history(
        &self,
        entry_id: Uuid,
    ) -> Result<AdminWordPublicationListResponse, LexiconServiceError> {
        let records = self
            .repository
            .publication_history(entry_id)
            .await
            .map_err(repository_error)?
            .ok_or(LexiconServiceError::WordNotFound)?;
        let publications = records
            .into_iter()
            .map(publication_from_record)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(AdminWordPublicationListResponse { publications })
    }

    pub async fn publication(
        &self,
        entry_id: Uuid,
        publication_id: Uuid,
    ) -> Result<AdminWordPublicationEnvelope, LexiconServiceError> {
        let record = self
            .repository
            .publication(entry_id, publication_id)
            .await
            .map_err(repository_error)?
            .ok_or(LexiconServiceError::PublicationNotFound)?;
        Ok(AdminWordPublicationEnvelope {
            publication: publication_from_record(record)?,
        })
    }

    pub async fn related_search(
        &self,
        actor_id: Uuid,
        query: RelatedSearchQuery,
        include_v3: bool,
    ) -> Result<RelatedSearchResponse, LexiconServiceError> {
        if query.page_size.is_some() && query.limit.is_some() {
            return Err(LexiconServiceError::InvalidField {
                field: "page_size",
                message: "page_size and deprecated limit must not be sent together",
            });
        }
        let page_size = query.page_size.or(query.limit).unwrap_or(20);
        let size_field = if query.page_size.is_some() {
            "page_size"
        } else {
            "limit"
        };
        if !(1..=100).contains(&page_size) {
            return Err(LexiconServiceError::InvalidField {
                field: size_field,
                message: "page size must be between 1 and 100",
            });
        }
        let v2 = query.match_mode.is_some()
            || query.exclude_exact.is_some()
            || query.page_size.is_some()
            || query.cursor.is_some();
        let q = query.q.unwrap_or_default();
        if q.contains('\0') {
            return Err(LexiconServiceError::InvalidField {
                field: "q",
                message: "q must not contain NUL characters",
            });
        }
        let q = q.trim();
        if q.is_empty() {
            return Ok(related_search_response(v2, Vec::new(), 0, None));
        }
        let normalized_q = normalize_headword(q)
            .map_err(|_| LexiconServiceError::InvalidField {
                field: "q",
                message: "q is not a valid headword search",
            })?
            .key;
        let match_mode = query.match_mode.unwrap_or(RelatedSearchMatchMode::Contains);
        let exclude_exact = query.exclude_exact.unwrap_or(false);
        let cursor = if let Some(encoded) = query.cursor.as_deref() {
            let cursor = decode_related_search_cursor(encoded, &self.related_search_cursor_key)
                .map_err(|_| LexiconServiceError::InvalidField {
                    field: "cursor",
                    message: "cursor is invalid",
                })?;
            if cursor.actor_id != actor_id
                || cursor.q != normalized_q
                || cursor.kind != query.kind
                || cursor.match_mode != match_mode
                || cursor.exclude_exact != exclude_exact
                || cursor.include_v3 != include_v3
                || cursor.page_size != page_size
            {
                return Err(LexiconServiceError::InvalidField {
                    field: "cursor",
                    message: "cursor does not match this search",
                });
            }
            cursor
        } else {
            RelatedSearchCursor {
                actor_id,
                q: normalized_q.clone(),
                kind: query.kind,
                match_mode,
                exclude_exact,
                include_v3,
                page_size,
                consumed: 0,
                last_kind: None,
                last_headword: None,
                last_status_rank: None,
                last_word_id: None,
            }
        };
        // 搜索是弱一致的 keyset 分页；无关写入不使游标失效。
        // 目标有效性由保存/发布重新验证，不用全局 outbox 行数代替业务校验。
        let records = self
            .repository
            .related_search(&RelatedSearchFilter {
                q: &normalized_q,
                kind: query.kind,
                include_v3,
                exact: match_mode == RelatedSearchMatchMode::Exact,
                exclude_exact,
                limit: i64::from(page_size),
                last_kind: cursor.last_kind,
                last_headword: cursor.last_headword.as_deref(),
                last_status_rank: cursor.last_status_rank,
                last_word_id: cursor.last_word_id,
            })
            .await
            .map_err(repository_error)?;
        let page_total = records
            .first()
            .map_or(0, |record| record.total.max(0) as u64);
        // count(*) OVER() 在游标条件之后计算，是本次查询的剩余数量。
        // total 只是已返回数 + 当前剩余数的估计，不能用首页 total 截断后续新增结果。
        let total = cursor.consumed + page_total;
        let has_more = page_total > records.len() as u64;
        let last_page_key = records.last().map(|record| record.sort_headword.clone());
        let last_status_rank = records.last().map(|record| record.status_rank);
        let results = records
            .into_iter()
            .map(|record| {
                if record.content_schema_version != 3 {
                    return Err(LexiconServiceError::UnsupportedSchemaVersion(
                        record.content_schema_version,
                    ));
                }
                {
                    let word: AdminWordV3 = serde_json::from_value(
                        crate::lexicon::voice_versions::stored_dubbing(record.snapshot),
                    )
                    .map_err(serialization_error)?;
                    let (entry_id, kind, presentation, forms, meanings) = (
                        word.id,
                        word.kind,
                        word.presentation,
                        word.forms,
                        word.meanings,
                    );
                    let status = None;
                    if entry_id != record.entry_id || v3_kind_string(kind) != record.kind {
                        return Err(repository_error(LexiconRepositoryError::Invariant(
                            "related-search snapshot identity does not match its entry",
                        )));
                    }
                    let matches = related_v3_matches(&forms, &normalized_q, match_mode)?;
                    if matches.is_empty() {
                        return Err(repository_error(LexiconRepositoryError::Invariant(
                            "related-search V3 surface does not exist in its publication snapshot",
                        )));
                    }
                    let senses = meanings
                        .pos
                        .iter()
                        .flat_map(|pos| &pos.senses)
                        .map(|sense| RelatedWordSenseV3 {
                            sense_id: sense.id,
                            gloss: published_sense_gloss(sense),
                        })
                        .collect();
                    Ok(RelatedWordResultV3 {
                        schema_version: 3,
                        entry_id,
                        kind,
                        status,
                        presentation,
                        matches,
                        senses,
                    })
                }
            })
            .collect::<Result<Vec<_>, LexiconServiceError>>()?;
        let consumed = cursor.consumed + results.len() as u64;
        let next_cursor = (v2 && !results.is_empty() && has_more).then(|| {
            let last = results.last().expect("non-empty page has a last result");
            let (last_kind, last_word_id) = (entry_kind_from_v3(last.kind), last.entry_id);
            let next = RelatedSearchCursor {
                consumed,
                last_kind: Some(last_kind),
                last_headword: last_page_key,
                last_status_rank,
                last_word_id: Some(last_word_id),
                ..cursor
            };
            encode_related_search_cursor(&next, &self.related_search_cursor_key)
        });
        Ok(related_search_response(v2, results, total, next_cursor))
    }

    pub async fn list(
        &self,
        _actor_id: Uuid,
        query: AdminWordListQuery,
        include_v3: bool,
    ) -> Result<AdminWordListResponse, LexiconServiceError> {
        let page = query.page.unwrap_or(1);
        let page_size = query.page_size.unwrap_or(20);
        if page == 0 {
            return Err(LexiconServiceError::InvalidField {
                field: "page",
                message: "page must be at least 1",
            });
        }
        if !(1..=100).contains(&page_size) {
            return Err(LexiconServiceError::InvalidField {
                field: "page_size",
                message: "page_size must be between 1 and 100",
            });
        }
        if let Some(level) = query.level.as_deref()
            && !valid_level(level)
        {
            return Err(LexiconServiceError::InvalidField {
                field: "level",
                message: "invalid CEFR level",
            });
        }
        if let (Some(from), Some(to)) = (query.created_from, query.created_to)
            && from >= to
        {
            return Err(LexiconServiceError::InvalidField {
                field: "created_to",
                message: "created_to must be later than created_from",
            });
        }
        for (field, value) in [
            ("q", query.q.as_deref()),
            ("headword", query.headword.as_deref()),
            ("gloss", query.gloss.as_deref()),
            ("pos", query.pos.as_deref()),
        ] {
            if value.is_some_and(|value| value.contains('\0')) {
                return Err(LexiconServiceError::InvalidField {
                    field,
                    message: "query text must not contain NUL characters",
                });
            }
        }

        let include_name_variants = query.include_name_variants == Some(true);
        let filter = ListFilter {
            q: trimmed(query.q),
            headword: trimmed(query.headword),
            created_by: query.created_by,
            gloss: trimmed(query.gloss),
            kind: query.kind.map(kind_string_owned),
            pos: trimmed(query.pos),
            level: query.level,
            status: query.status.map(status_string_owned),
            created_from: query.created_from,
            created_to: query.created_to,
            limit: page_size as i64,
            offset: (i64::from(page) - 1) * i64::from(page_size),
            include_v3,
        };
        let records = self
            .repository
            .list(&filter)
            .await
            .map_err(repository_error)?;
        let total = if let Some(record) = records.first() {
            record.total
        } else {
            self.repository
                .list_total(&filter)
                .await
                .map_err(repository_error)?
        };
        // 引用汇总单独一次批量查询：塞进列表主 SQL 会让本就复杂的查询更难维护，
        // 而这一次往返的代价远低于逐行标量子查询。
        let entry_ids = records.iter().map(|record| record.id).collect::<Vec<_>>();
        let annotation_visible_ids = self.annotation_visible_entry_ids(&entry_ids).await?;
        let mut reference_summaries = entry_reference_summaries(
            self.repository
                .entry_reference_rows(&entry_ids)
                .await
                .map_err(repository_error)?,
        );
        let sentence_counts: Vec<(Uuid, i64)> = sqlx::query_as("SELECT target_entry_id,count(DISTINCT sentence_id) FROM lexicon.shared_sentence_annotations WHERE target_entry_id=ANY($1) GROUP BY target_entry_id")
            .bind(&entry_ids).fetch_all(self.repository.pool()).await.map_err(database_error)?;
        for (target, count) in sentence_counts {
            let summary = reference_summaries.entry(target).or_default();
            summary.total = summary
                .total
                .saturating_add(u32::try_from(count).unwrap_or(u32::MAX));
            summary.truncated = summary.total as usize > summary.previews.len();
        }
        let words = records
            .into_iter()
            .map(|record| {
                let status = if record.is_archived {
                    AdminWordStatus::Archived
                } else if record.is_published {
                    AdminWordStatus::Published
                } else {
                    AdminWordStatus::Draft
                };
                if record.content_schema_version != 3 {
                    return Err(LexiconServiceError::UnsupportedSchemaVersion(
                        record.content_schema_version,
                    ));
                }
                {
                    {
                        let forms = if include_name_variants
                            || record.presentation_label.is_none()
                            || record.presentation_surfaces.is_none()
                            || record.presentation_strategy.is_none()
                        {
                            Some(
                                serde_json::from_value::<DraftFormsStepContentV3>(
                                    crate::lexicon::voice_versions::stored_dubbing(record.forms),
                                )
                                .map_err(serialization_error)?,
                            )
                        } else {
                            None
                        };
                        let mut presentation = match (
                            record.presentation_label,
                            record.presentation_surfaces,
                            record.presentation_strategy,
                        ) {
                            (Some(label), Some(matched_surfaces), Some(strategy_version)) => {
                                EntryPresentationV3 {
                                    label,
                                    matched_surfaces,
                                    strategy_version,
                                }
                            }
                            _ => crate::lexicon::v3_projection::presentation_from_native_forms(
                                record.id,
                                forms.as_ref().ok_or_else(invariant_record)?,
                            )
                            .map_err(|_| invariant_record())?,
                        };
                        let initial_headwords = record
                            .initial_headwords
                            .map(serde_json::from_value::<WordHeadwordsV2>)
                            .transpose()
                            .map_err(serialization_error)?;
                        let name_variants = if include_name_variants {
                            Some(
                                crate::lexicon::v3_projection::name_variants_from_native_forms(
                                    forms.as_ref().ok_or_else(invariant_record)?,
                                    initial_headwords.as_ref(),
                                )
                                .map_err(|_| invariant_record())?,
                            )
                        } else {
                            None
                        };
                        // 空词形仍是可找回的草稿；初始名称只用于展示，不生成词面匹配。
                        if presentation.matched_surfaces.is_empty() {
                            if let Some(headwords) = initial_headwords.as_ref() {
                                presentation.label = ordered_headword_sides(headwords)
                                    .into_iter()
                                    .map(|(_, spelling)| spelling)
                                    .collect::<Vec<_>>()
                                    .join(" / ");
                            } else if let Some(surface) = record.detection_surface {
                                presentation.label = surface;
                            }
                        }
                        Ok(AdminWordListItemV3 {
                            schema_version: 3,
                            id: record.id,
                            kind: parse_v3_kind(&record.kind).ok_or_else(invariant_record)?,
                            presentation,
                            name_variants,
                            dialects: v3_list_dialects(&record.form_group_spelling_modes),
                            revision: record.revision,
                            lifecycle_revision: record.lifecycle_revision,
                            annotation_visible: annotation_visible_ids.contains(&record.id),
                            annotation: record.annotation,
                            annotation_revision: record.annotation_revision,
                            gloss: record.gloss,
                            pos_list: record.pos_list,
                            levels: record.levels,
                            status,
                            published_revision: record.published_revision,
                            has_unpublished_changes: record.has_unpublished_changes,
                            max_reachable_step: max_reachable_step(&record.completed_steps),
                            created_by_name: record.created_by_name,
                            updated_by_name: record.updated_by_name,
                            created_by: record.created_by,
                            reference_summary: reference_summaries
                                .remove(&record.id)
                                .unwrap_or_default(),
                            created_at: record.created_at,
                            updated_at: record.updated_at,
                        })
                    }
                }
            })
            .collect::<Result<Vec<_>, LexiconServiceError>>()?;
        Ok(AdminWordListResponse {
            words,
            page: AdminWordListPage {
                page,
                page_size,
                total,
            },
        })
    }

    pub async fn creators(
        &self,
        include_v3: bool,
    ) -> Result<Vec<AdminWordCreator>, LexiconServiceError> {
        Ok(self
            .repository
            .creators(include_v3)
            .await
            .map_err(repository_error)?
            .into_iter()
            .map(|(id, display_name)| AdminWordCreator { id, display_name })
            .collect())
    }

    pub async fn stats(&self, include_v3: bool) -> Result<AdminWordStats, LexiconServiceError> {
        let record = self
            .repository
            .stats(include_v3)
            .await
            .map_err(repository_error)?;
        Ok(AdminWordStats {
            total: record.total,
            today: record.today,
            month: record.month,
        })
    }
}

fn publication_from_record(
    record: PublicationReadRecord,
) -> Result<AdminWordPublicationV3, LexiconServiceError> {
    if record.content_schema_version != 3 {
        return Err(LexiconServiceError::UnsupportedSchemaVersion(
            record.content_schema_version,
        ));
    }
    let word: AdminWordV3 = serde_json::from_value(crate::lexicon::voice_versions::stored_dubbing(
        record.snapshot,
    ))
    .map_err(serialization_error)?;
    Ok(AdminWordPublicationV3 {
        rollback_of_publication_id: record.rollback_of_publication_id,
        schema_version: 3,
        publication_id: record.id,
        entry_id: record.entry_id,
        publication_number: record.publication_number,
        source_revision: record.source_revision,
        word,
        published_by_admin_id: record.published_by_admin_id,
        published_at: record.published_at,
        is_current: record.is_current,
    })
}

/// V3 列表行的方言摘要，按变化组**当前**的拼写设置聚合：任一组区分英美 → `[uk, us]`，
/// 否则 `[common]`；还没有任何变化组时给空数组，前端显示为未知。
/// 建条 step 1 的英美选择只是 `v3_entry_state.initial_headwords` 里的快照，之后各组
/// 在词形步各改各的，所以这里不看它。
fn v3_list_dialects(form_group_spelling_modes: &[String]) -> Vec<Dialect> {
    if form_group_spelling_modes.is_empty() {
        Vec::new()
    } else if form_group_spelling_modes
        .iter()
        .any(|mode| mode == "distinguish")
    {
        vec![Dialect::Uk, Dialect::Us]
    } else {
        vec![Dialect::Common]
    }
}

/// 把展开的引用行折叠成按 target 分组的汇总。
/// `total` 来自 SQL 窗口函数（去重后的引用方总数），不是 previews 的长度——
/// previews 只保留前 5 条。
fn entry_reference_summaries(
    rows: Vec<EntryReferenceRow>,
) -> std::collections::HashMap<Uuid, EntryReferenceSummary> {
    let mut summaries: std::collections::HashMap<Uuid, EntryReferenceSummary> =
        std::collections::HashMap::new();
    for row in rows {
        let Some(source_kind) = parse_entry_reference_kind(&row.kind) else {
            continue;
        };
        let Some(source_status) = parse_admin_word_status(&row.source_status) else {
            continue;
        };
        let summary = summaries
            .entry(row.target_id)
            .or_insert_with(|| EntryReferenceSummary {
                total: 0,
                previews: Vec::new(),
                truncated: false,
            });
        summary.total = u32::try_from(row.total).unwrap_or(u32::MAX);
        summary.previews.push(EntryReferencePreview {
            source_word_id: row.source_id,
            source_headword: row.source_headword,
            source_status,
            source_kind,
        });
        summary.truncated = summary.total as usize > summary.previews.len();
    }
    summaries
}

fn parse_entry_reference_kind(value: &str) -> Option<EntryReferenceKind> {
    match value {
        "relation" => Some(EntryReferenceKind::Relation),
        "relation_prebound" => Some(EntryReferenceKind::RelationPrebound),
        "sentence_link" => Some(EntryReferenceKind::SentenceLink),
        "publication_sense_ref" => Some(EntryReferenceKind::PublicationSenseRef),
        "sentence_association" => Some(EntryReferenceKind::SentenceAssociation),
        "phrase_component" => Some(EntryReferenceKind::PhraseComponent),
        _ => None,
    }
}

fn parse_admin_word_status(value: &str) -> Option<AdminWordStatus> {
    match value {
        "draft" => Some(AdminWordStatus::Draft),
        "published" => Some(AdminWordStatus::Published),
        "archived" => Some(AdminWordStatus::Archived),
        _ => None,
    }
}

#[cfg(test)]
mod related_search_cursor_tests {
    use super::*;

    fn cursor() -> RelatedSearchCursor {
        RelatedSearchCursor {
            actor_id: Uuid::nil(),
            q: "workspace".to_owned(),
            kind: Some(EntryKind::Word),
            match_mode: RelatedSearchMatchMode::Exact,
            exclude_exact: false,
            include_v3: true,
            page_size: 20,
            consumed: 20,
            last_kind: Some(EntryKind::Word),
            last_headword: Some("workspace".to_owned()),
            last_status_rank: Some(1),
            last_word_id: Some(Uuid::nil()),
        }
    }

    #[test]
    fn cursor_round_trip_is_keyed_and_tamper_evident() {
        let encoded = encode_related_search_cursor(&cursor(), b"correct-key");
        let decoded = decode_related_search_cursor(&encoded, b"correct-key").unwrap();
        assert_eq!(decoded.actor_id, Uuid::nil());
        assert_eq!(decoded.consumed, 20);
        assert!(decoded.include_v3);
        assert_eq!(decoded.last_headword.as_deref(), Some("workspace"));
        assert_eq!(decoded.last_status_rank, Some(1));
        assert!(decode_related_search_cursor(&encoded, b"wrong-key").is_err());

        let mut bytes = URL_SAFE_NO_PAD.decode(&encoded).unwrap();
        *bytes.last_mut().unwrap() ^= 1;
        let tampered = URL_SAFE_NO_PAD.encode(bytes);
        assert!(decode_related_search_cursor(&tampered, b"correct-key").is_err());
    }
}

#[cfg(test)]
mod v3_list_dialects_tests {
    use super::*;

    #[test]
    fn list_dialects_follow_current_spelling_modes() {
        let cases: &[(&[&str], &[Dialect])] = &[
            (&["unified", "distinguish"], &[Dialect::Uk, Dialect::Us]),
            (&["unified"], &[Dialect::Common]),
            (&[], &[]),
        ];
        for &(modes, expected) in cases {
            let modes = modes
                .iter()
                .map(|mode| (*mode).to_owned())
                .collect::<Vec<_>>();
            assert_eq!(v3_list_dialects(&modes), expected, "{modes:?}");
        }
    }
}
