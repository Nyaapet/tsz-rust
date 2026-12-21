use super::*;

impl LexiconRepository {
    pub(crate) async fn related_search(
        &self,
        filter: &RelatedSearchFilter<'_>,
    ) -> Result<Vec<RelatedSearchRecord>, LexiconRepositoryError> {
        sqlx::query_as::<_, RelatedSearchRecord>(
            r#"
            WITH searchable_entry AS (
                SELECT entry.id,
                       entry.kind,
                       publication.id AS publication_id,
                       NULL::bigint AS source_revision,
                       publication.content_schema_version,
                       publication.snapshot,
                       'published'::text AS status,
                       0::smallint AS status_rank,
                       -- 只作排序/游标键；必须与服务端展示字段逐字符相同。
                       -- V2 并列拼写仍按管理员主词侧在前；V3 没有主词，直接使用
                       -- publication snapshot 内冻结的 presentation label。
                       CASE publication.content_schema_version
                           WHEN 3 THEN COALESCE(
                               publication.snapshot #>> '{presentation,label}',
                               ''
                           )
                           ELSE CASE publication.snapshot #>> '{headwords,mode}'
                               WHEN 'unified' THEN
                                   COALESCE(publication.snapshot #>> '{headwords,common}', '')
                               WHEN 'distinguish' THEN
                                   CASE WHEN publication.snapshot #>> '{headwords,source_dialect}' = 'us'
                                       THEN concat_ws(
                                           ' / ',
                                           NULLIF(publication.snapshot #>> '{headwords,us}', ''),
                                           NULLIF(publication.snapshot #>> '{headwords,uk}', '')
                                       )
                                       ELSE concat_ws(
                                           ' / ',
                                           NULLIF(publication.snapshot #>> '{headwords,uk}', ''),
                                           NULLIF(publication.snapshot #>> '{headwords,us}', '')
                                       )
                                   END
                               ELSE ''
                           END
                       END AS sort_headword
                FROM lexicon.entries entry
                JOIN lexicon.entry_publications publication
                  ON publication.id = entry.current_publication_id
                 AND publication.entry_id = entry.id
                WHERE entry.archived_at IS NULL
            )
            SELECT id AS entry_id,
                   kind,
                   content_schema_version,
                   snapshot,
                   status,
                   status_rank,
                   COALESCE((
                       SELECT array_agg(DISTINCT labels.code ORDER BY labels.code)
                       FROM (
                           SELECT part.code
                           FROM lexicon.entry_publication_part_of_speech_refs pos_ref
                           JOIN catalog.parts_of_speech part
                             ON part.id = pos_ref.part_of_speech_id
                           WHERE searchable_entry.status = 'published'
                             AND pos_ref.publication_id = searchable_entry.publication_id
                             AND pos_ref.entry_id = searchable_entry.id
                       ) labels
                   ), ARRAY[]::text[]) AS pos_labels,
                   sort_headword,
                   count(*) OVER() AS total
            FROM searchable_entry
            WHERE ($10::boolean OR content_schema_version = 2)
              AND ($1::text IS NULL OR kind = $1)
              AND EXISTS (
                        SELECT 1
                        FROM lexicon.surface_sources surface
                        WHERE surface.entry_id = searchable_entry.id
                          AND surface.content_schema_version = searchable_entry.content_schema_version
                          AND surface.publication_id = searchable_entry.publication_id
                          AND surface.content_scope = 'current_publication'
                          AND (
                              (searchable_entry.content_schema_version = 2
                                  AND surface.source_kind = 'headword')
                              OR (searchable_entry.content_schema_version = 3
                                  AND surface.source_kind = 'form_variant')
                          )
                          AND surface.is_deleted = FALSE
                          -- 两档共用上面整段词面可见性条件，只有这里不同：exact 只认整条
                          -- 词面相同；另一档按词匹配——整条词面相同，或按空格切开后有一个词
                          -- 与关键词完全相同（连字符不拆，well-known 算一个词）。关键词本身
                          -- 是短语时走前一半，「give up」要能搜到「give up」。半截拼写搜不到。
                          AND CASE
                                WHEN $2 THEN surface.normalized_surface = $4
                                ELSE surface.normalized_surface = $4
                                    OR EXISTS (
                                        SELECT 1
                                        FROM unnest(
                                            string_to_array(
                                                surface.normalized_surface, ' '
                                            )
                                        ) AS token
                                        WHERE token = $4
                                    )
                              END
                    )
              -- 按词匹配那一路把完全相同的那条让给 exact 档，免得同一条出现两次。
              AND NOT EXISTS (
                        SELECT 1
                        FROM lexicon.surface_sources surface
                        WHERE surface.entry_id = searchable_entry.id
                          AND surface.content_schema_version = searchable_entry.content_schema_version
                          AND surface.publication_id = searchable_entry.publication_id
                          AND surface.content_scope = 'current_publication'
                          AND (
                              (searchable_entry.content_schema_version = 2
                                  AND surface.source_kind = 'headword')
                              OR (searchable_entry.content_schema_version = 3
                                  AND surface.source_kind = 'form_variant')
                          )
                          AND surface.is_deleted = FALSE
                          AND $3
                          AND surface.normalized_surface = $4
                    )
              AND ($5::text IS NULL OR (
                    kind,
                    sort_headword COLLATE "C",
                    status_rank,
                    id
                  ) > ($5, $6 COLLATE "C", $7, $8)
              )
            ORDER BY kind ASC, sort_headword COLLATE "C" ASC, status_rank ASC, id ASC
            LIMIT $9
            "#,
        )
        .bind(filter.kind.map(kind_string))
        .bind(filter.exact)
        .bind(filter.exclude_exact)
        .bind(filter.q)
        .bind(filter.last_kind.map(kind_string))
        .bind(filter.last_headword)
        .bind(filter.last_status_rank)
        .bind(filter.last_word_id)
        .bind(filter.limit)
        .bind(filter.include_v3)
        .fetch_all(&self.pool)
        .await
        .map_err(LexiconRepositoryError::Database)
    }

    pub(crate) async fn list(
        &self,
        filter: &ListFilter,
    ) -> Result<Vec<ListEntryRecord>, LexiconRepositoryError> {
        sqlx::query_as::<_, ListEntryRecord>(
            r#"
            SELECT entry.id,
                   entry.content_schema_version,
                   entry.kind,
                   entry.revision,
                   entry.lifecycle_revision, entry.annotation, entry.annotation_revision,
                   editor.forms,
                   state.initial_headwords,
                   entry.detection_snapshot ->> 'normalized_surface' AS detection_surface,
                   presentation.label AS presentation_label,
                   presentation.matched_surfaces AS presentation_surfaces,
                   presentation.strategy_version AS presentation_strategy,
                   COALESCE((
                       SELECT variant.plain_text
                       FROM lexicon.definitions definition
                       JOIN lexicon.text_variants variant ON variant.owner_node_id = definition.id
                       WHERE definition.entry_id = entry.id
                         AND definition.language = 'zh'
                         AND variant.field_role = 'content'
                       ORDER BY definition.sort_order, definition.id, variant.sort_order, variant.id
                       LIMIT 1
                   ), '') AS gloss,
                   COALESCE((
                       SELECT array_agg(part.code ORDER BY pos.sort_order, pos.id)
                       FROM lexicon.entry_pos pos
                       JOIN catalog.parts_of_speech part ON part.id = pos.part_of_speech_id
                       WHERE pos.entry_id = entry.id
                   ), ARRAY[]::text[]) AS pos_list,
                   COALESCE((
                       SELECT array_agg(l ORDER BY ord)
                       FROM unnest(public.cefr_levels_through('C2')) WITH ORDINALITY AS level(l,ord)
                       WHERE EXISTS (SELECT FROM lexicon.senses sense WHERE sense.entry_id = entry.id AND sense.level=l)
                   ), ARRAY[]::text[]) AS levels,
                   -- V3 列表的方言摘要按变化组当前设置聚合：step 1 的英美选择只是建条快照，
                   -- 之后各组在词形步各改各的。组上的 spelling_mode 是 NOT NULL，不用滤空。
                   COALESCE((
                       SELECT array_agg(DISTINCT form_group.spelling_mode)
                       FROM lexicon.v3_form_groups form_group
                       WHERE form_group.entry_id = entry.id
                   ), ARRAY[]::text[]) AS form_group_spelling_modes,
                   entry.current_publication_id IS NOT NULL AS is_published,
                   publication.source_revision AS published_revision,
                   publication.source_revision IS NOT NULL
                       AND publication.source_revision <> entry.revision
                       AS has_unpublished_changes,
                   entry.archived_at IS NOT NULL AS is_archived,
                   COALESCE((
                       SELECT array_agg(progress.step ORDER BY CASE progress.step
                           WHEN 'basics' THEN 1 WHEN 'forms' THEN 2 WHEN 'meanings' THEN 3 END)
                       FROM lexicon.entry_step_progress progress
                       WHERE progress.entry_id = entry.id
                   ), ARRAY[]::text[]) AS completed_steps,
                   creator.display_name AS created_by_name,
                   updater.display_name AS updated_by_name,
                   entry.created_by_admin_id AS created_by,
                   entry.created_at,
                   entry.updated_at,
                   count(*) OVER() AS total
            FROM lexicon.entries entry
            JOIN admins creator ON creator.id = entry.created_by_admin_id
            JOIN admins updater ON updater.id = entry.updated_by_admin_id
            LEFT JOIN lexicon.v3_entry_state state ON state.entry_id = entry.id
            JOIN lexicon.entry_editor_projection editor ON editor.entry_id = entry.id
            LEFT JOIN lexicon.entry_publications publication
                ON publication.id = entry.current_publication_id
            LEFT JOIN lexicon.entry_presentation_projection presentation
                ON presentation.entry_id = entry.id
               AND presentation.source_revision = entry.revision
            WHERE (
                    ($6::text IS NULL AND entry.archived_at IS NULL)
                    OR ($6 = 'draft' AND entry.archived_at IS NULL AND entry.current_publication_id IS NULL)
                    OR ($6 = 'published' AND entry.archived_at IS NULL AND entry.current_publication_id IS NOT NULL)
                    OR ($6 = 'archived' AND entry.archived_at IS NOT NULL)
                  )
              AND ($11::boolean OR entry.content_schema_version = 2)
              AND ($1::text IS NULL OR creator.display_name ILIKE '%' || $1 || '%'
                   -- 空草稿按初始名称找回；已有有效词面的词条沿用当前词面搜索。
                   OR (NOT EXISTS (
                       SELECT 1 FROM lexicon.surface_sources source
                       WHERE source.entry_id = entry.id AND source.is_deleted = FALSE
                   ) AND (
                       state.initial_headwords ->> 'common' ILIKE '%' || $1 || '%'
                       OR state.initial_headwords ->> 'uk' ILIKE '%' || $1 || '%'
                       OR state.initial_headwords ->> 'us' ILIKE '%' || $1 || '%'
                       OR (state.initial_headwords IS NULL
                           AND entry.detection_snapshot ->> 'normalized_surface' ILIKE '%' || $1 || '%')
                   ))
                   OR EXISTS (
                       SELECT 1 FROM lexicon.surface_sources surface
                       WHERE surface.entry_id = entry.id
                         AND surface.content_schema_version = 3
                         AND surface.is_deleted = FALSE
                         AND surface.source_revision = entry.revision
                         AND surface.surface ILIKE '%' || $1 || '%'
                   )
                   -- 还没填词形的在途草稿没有词面记录可匹配，按展示投影里的词面摘要找。
                   OR EXISTS (
                       SELECT 1 FROM lexicon.entry_presentation_projection draft_label
                       WHERE draft_label.entry_id = entry.id
                         AND draft_label.source_revision = entry.revision
                         AND array_to_string(draft_label.matched_surfaces, ' ')
                             ILIKE '%' || $1 || '%'
                   ))
              AND ($12::text IS NULL
                   -- 空草稿按初始名称找回；已有有效词面的词条沿用当前词面搜索。
                   OR (NOT EXISTS (
                       SELECT 1 FROM lexicon.surface_sources source
                       WHERE source.entry_id = entry.id AND source.is_deleted = FALSE
                   ) AND (
                       state.initial_headwords ->> 'common' ILIKE '%' || $12 || '%'
                       OR state.initial_headwords ->> 'uk' ILIKE '%' || $12 || '%'
                       OR state.initial_headwords ->> 'us' ILIKE '%' || $12 || '%'
                       OR (state.initial_headwords IS NULL
                           AND entry.detection_snapshot ->> 'normalized_surface' ILIKE '%' || $12 || '%')
                   ))
                   OR EXISTS (
                       SELECT 1 FROM lexicon.surface_sources surface
                       WHERE surface.entry_id = entry.id
                         AND surface.content_schema_version = 3
                         AND surface.is_deleted = FALSE
                         AND surface.source_revision = entry.revision
                         AND surface.surface ILIKE '%' || $12 || '%'
                   )
                   -- 还没填词形的在途草稿没有词面记录可匹配，按展示投影里的词面摘要找。
                   OR EXISTS (
                       SELECT 1 FROM lexicon.entry_presentation_projection draft_label
                       WHERE draft_label.entry_id = entry.id
                         AND draft_label.source_revision = entry.revision
                         AND array_to_string(draft_label.matched_surfaces, ' ')
                             ILIKE '%' || $12 || '%'
                   ))
              AND ($13::uuid IS NULL OR entry.created_by_admin_id = $13)
              AND ($2::text IS NULL OR EXISTS (
                   SELECT 1 FROM lexicon.text_variants v
                   JOIN lexicon.definitions d ON d.id = v.owner_node_id
                   WHERE d.entry_id = entry.id AND v.plain_text ILIKE '%' || $2 || '%'
              ))
              AND ($3::text IS NULL OR entry.kind = $3)
              AND ($4::text IS NULL OR EXISTS (
                   SELECT 1 FROM lexicon.entry_pos p
                   JOIN catalog.parts_of_speech c ON c.id = p.part_of_speech_id
                   WHERE p.entry_id = entry.id AND c.code = $4
              ))
              AND ($5::text IS NULL OR EXISTS (
                   SELECT 1 FROM lexicon.senses s WHERE s.entry_id = entry.id AND s.level = $5
              ))
              AND ($7::timestamptz IS NULL OR entry.created_at >= $7)
              AND ($8::timestamptz IS NULL OR entry.created_at < $8)
            ORDER BY entry.created_at DESC, entry.id DESC
            LIMIT $9 OFFSET $10
            "#,
        )
        .bind(filter.q.as_deref())
        .bind(filter.gloss.as_deref())
        .bind(filter.kind.as_deref())
        .bind(filter.pos.as_deref())
        .bind(filter.level.as_deref())
        .bind(filter.status.as_deref())
        .bind(filter.created_from)
        .bind(filter.created_to)
        .bind(filter.limit)
        .bind(filter.offset)
        .bind(filter.include_v3)
        .bind(filter.headword.as_deref())
        .bind(filter.created_by)
        .fetch_all(&self.pool)
        .await
        .map_err(LexiconRepositoryError::Database)
    }

    pub(crate) async fn list_total(
        &self,
        filter: &ListFilter,
    ) -> Result<i64, LexiconRepositoryError> {
        sqlx::query_scalar(
            r#"
            SELECT count(*)::bigint
            FROM lexicon.entries entry
            JOIN admins creator ON creator.id = entry.created_by_admin_id
            LEFT JOIN lexicon.v3_entry_state state ON state.entry_id = entry.id
            -- 列表主查询对编辑投影是 INNER JOIN，没有投影行的词条根本不会出现在
            -- 结果里；这里不带同样的条件，翻到空页时回退算出的总数会比实际多。
            WHERE EXISTS (
                    SELECT 1
                    FROM lexicon.entry_editor_projection editor
                    WHERE editor.entry_id = entry.id
                  )
              AND (
                    ($6::text IS NULL AND entry.archived_at IS NULL)
                    OR ($6 = 'draft' AND entry.archived_at IS NULL AND entry.current_publication_id IS NULL)
                    OR ($6 = 'published' AND entry.archived_at IS NULL AND entry.current_publication_id IS NOT NULL)
                    OR ($6 = 'archived' AND entry.archived_at IS NOT NULL)
                  )
              AND ($9::boolean OR entry.content_schema_version = 2)
              AND ($1::text IS NULL OR creator.display_name ILIKE '%' || $1 || '%'
                   -- 空草稿按初始名称找回；已有有效词面的词条沿用当前词面搜索。
                   OR (NOT EXISTS (
                       SELECT 1 FROM lexicon.surface_sources source
                       WHERE source.entry_id = entry.id AND source.is_deleted = FALSE
                   ) AND (
                       state.initial_headwords ->> 'common' ILIKE '%' || $1 || '%'
                       OR state.initial_headwords ->> 'uk' ILIKE '%' || $1 || '%'
                       OR state.initial_headwords ->> 'us' ILIKE '%' || $1 || '%'
                       OR (state.initial_headwords IS NULL
                           AND entry.detection_snapshot ->> 'normalized_surface' ILIKE '%' || $1 || '%')
                   ))
                   OR EXISTS (
                       SELECT 1 FROM lexicon.surface_sources surface
                       WHERE surface.entry_id = entry.id
                         AND surface.content_schema_version = 3
                         AND surface.is_deleted = FALSE
                         AND surface.source_revision = entry.revision
                         AND surface.surface ILIKE '%' || $1 || '%'
                   )
                   -- 还没填词形的在途草稿没有词面记录可匹配，按展示投影里的词面摘要找。
                   OR EXISTS (
                       SELECT 1 FROM lexicon.entry_presentation_projection draft_label
                       WHERE draft_label.entry_id = entry.id
                         AND draft_label.source_revision = entry.revision
                         AND array_to_string(draft_label.matched_surfaces, ' ')
                             ILIKE '%' || $1 || '%'
                   ))
              AND ($10::text IS NULL
                   -- 空草稿按初始名称找回；已有有效词面的词条沿用当前词面搜索。
                   OR (NOT EXISTS (
                       SELECT 1 FROM lexicon.surface_sources source
                       WHERE source.entry_id = entry.id AND source.is_deleted = FALSE
                   ) AND (
                       state.initial_headwords ->> 'common' ILIKE '%' || $10 || '%'
                       OR state.initial_headwords ->> 'uk' ILIKE '%' || $10 || '%'
                       OR state.initial_headwords ->> 'us' ILIKE '%' || $10 || '%'
                       OR (state.initial_headwords IS NULL
                           AND entry.detection_snapshot ->> 'normalized_surface' ILIKE '%' || $10 || '%')
                   ))
                   OR EXISTS (
                       SELECT 1 FROM lexicon.surface_sources surface
                       WHERE surface.entry_id = entry.id
                         AND surface.content_schema_version = 3
                         AND surface.is_deleted = FALSE
                         AND surface.source_revision = entry.revision
                         AND surface.surface ILIKE '%' || $10 || '%'
                   )
                   -- 还没填词形的在途草稿没有词面记录可匹配，按展示投影里的词面摘要找。
                   OR EXISTS (
                       SELECT 1 FROM lexicon.entry_presentation_projection draft_label
                       WHERE draft_label.entry_id = entry.id
                         AND draft_label.source_revision = entry.revision
                         AND array_to_string(draft_label.matched_surfaces, ' ')
                             ILIKE '%' || $10 || '%'
                   ))
              AND ($11::uuid IS NULL OR entry.created_by_admin_id = $11)
              AND ($2::text IS NULL OR EXISTS (
                   SELECT 1 FROM lexicon.text_variants v
                   JOIN lexicon.definitions d ON d.id = v.owner_node_id
                   WHERE d.entry_id = entry.id AND v.plain_text ILIKE '%' || $2 || '%'
              ))
              AND ($3::text IS NULL OR entry.kind = $3)
              AND ($4::text IS NULL OR EXISTS (
                   SELECT 1 FROM lexicon.entry_pos p
                   JOIN catalog.parts_of_speech c ON c.id = p.part_of_speech_id
                   WHERE p.entry_id = entry.id AND c.code = $4
              ))
              AND ($5::text IS NULL OR EXISTS (
                   SELECT 1 FROM lexicon.senses s WHERE s.entry_id = entry.id AND s.level = $5
              ))
              AND ($7::timestamptz IS NULL OR entry.created_at >= $7)
              AND ($8::timestamptz IS NULL OR entry.created_at < $8)
            "#,
        )
        .bind(filter.q.as_deref())
        .bind(filter.gloss.as_deref())
        .bind(filter.kind.as_deref())
        .bind(filter.pos.as_deref())
        .bind(filter.level.as_deref())
        .bind(filter.status.as_deref())
        .bind(filter.created_from)
        .bind(filter.created_to)
        .bind(filter.include_v3)
        .bind(filter.headword.as_deref())
        .bind(filter.created_by)
        .fetch_one(&self.pool)
        .await
        .map_err(LexiconRepositoryError::Database)
    }

    pub(crate) async fn creators(
        &self,
        include_v3: bool,
    ) -> Result<Vec<(Uuid, String)>, LexiconRepositoryError> {
        sqlx::query_as(
            "SELECT DISTINCT creator.id, creator.display_name
             FROM admins creator JOIN lexicon.entries entry ON entry.created_by_admin_id = creator.id
             JOIN lexicon.entry_editor_projection editor ON editor.entry_id = entry.id
             WHERE ($1 OR entry.content_schema_version = 2)
             ORDER BY creator.display_name, creator.id",
        )
        .bind(include_v3)
        .fetch_all(&self.pool)
        .await
        .map_err(LexiconRepositoryError::Database)
    }

    pub(crate) async fn stats(
        &self,
        include_v3: bool,
    ) -> Result<StatsRecord, LexiconRepositoryError> {
        sqlx::query_as::<_, StatsRecord>(
            r#"
            SELECT count(*)::bigint AS total,
                   count(*) FILTER (
                       WHERE (created_at AT TIME ZONE 'Asia/Shanghai')::date =
                             (now() AT TIME ZONE 'Asia/Shanghai')::date
                   )::bigint AS today,
                   count(*) FILTER (
                       WHERE date_trunc('month', created_at AT TIME ZONE 'Asia/Shanghai') =
                             date_trunc('month', now() AT TIME ZONE 'Asia/Shanghai')
                   )::bigint AS month
            FROM lexicon.entries entry
            WHERE entry.archived_at IS NULL
              AND ($1 OR entry.content_schema_version = 2)
            "#,
        )
        .bind(include_v3)
        .fetch_one(&self.pool)
        .await
        .map_err(LexiconRepositoryError::Database)
    }

    /// 批量查询一页词条各自「被谁引用」。**一次往返查完整页**——逐行标量子查询在
    /// 100 行 × 6 类下会退化成 600 次探查。
    ///
    /// 口径与 `delete_never_published_entry` 的入站引用拦截严格一致：
    /// 按引用方词条去重、含草稿引用、排除自引用。两处若各写一套迟早漂移，
    /// 就会出现「显示 0 引用却删不掉」——比不显示更糟。
    pub(crate) async fn entry_reference_rows(
        &self,
        entry_ids: &[Uuid],
    ) -> Result<Vec<EntryReferenceRow>, LexiconRepositoryError> {
        if entry_ids.is_empty() {
            return Ok(Vec::new());
        }
        sqlx::query_as::<_, EntryReferenceRow>(
            r#"
            WITH refs AS (
                -- 1 关联词已绑定：直接用 relations.target_entry_id，不要 JOIN nodes 取
                -- entry_id——JOIN 写法会退化成 Seq Scan，直接用则走 target_idx。
                SELECT relation.target_entry_id AS target_id,
                       relation.entry_id AS source_id,
                       'relation' AS kind
                  FROM lexicon.relations relation
                 WHERE relation.target_entry_id = ANY($1)
                   AND relation.entry_id <> relation.target_entry_id
                UNION ALL
                -- 2 关联词预绑定待物化
                SELECT relation.prebound_target_entry_id,
                       relation.entry_id,
                       'relation_prebound'
                  FROM lexicon.relations relation
                 WHERE relation.prebound_target_entry_id = ANY($1)
                   AND relation.entry_id <> relation.prebound_target_entry_id
                UNION ALL
                -- 3 例句关联已生效
                SELECT link.target_entry_id, link.entry_id, 'sentence_link'
                  FROM lexicon.sentence_links link
                 WHERE link.target_entry_id = ANY($1)
                   AND link.entry_id <> link.target_entry_id
                UNION ALL
                -- 4 已发布内容的词义引用
                SELECT sense_ref.target_entry_id, sense_ref.entry_id, 'publication_sense_ref'
                  FROM lexicon.entry_publication_sense_refs sense_ref
                 WHERE sense_ref.target_entry_id = ANY($1)
                   AND sense_ref.entry_id <> sense_ref.target_entry_id
                UNION ALL
                -- 5 例句关联待认领
                SELECT association.target_entry_id, association.entry_id, 'sentence_association'
                  FROM lexicon.sentence_associations association
                 WHERE association.target_entry_id = ANY($1)
                   AND association.entry_id <> association.target_entry_id
                UNION ALL
                -- 6 V3 短语把本词条当作成分（B1 期间变体级与释义级双源并存）
                SELECT usage.target_entry_id, usage.entry_id, 'phrase_component'
                  FROM lexicon.v3_phrase_variant_component_usages usage
                 WHERE usage.target_entry_id = ANY($1)
                   AND usage.entry_id <> usage.target_entry_id
                UNION ALL
                SELECT usage.target_entry_id, usage.entry_id, 'phrase_component'
                  FROM lexicon.v3_phrase_sense_component_usages usage
                 -- state 谓词是为了走 target_idx 那条部分索引；未解析行的 target_entry_id
                 -- 恒为 NULL（形状 CHECK 保证），所以对结果集没有影响。
                 WHERE usage.state = 'resolved'
                   AND usage.target_entry_id = ANY($1)
                   AND usage.entry_id <> usage.target_entry_id
            ),
            deduped AS (
                -- 同一引用方通过多条路径引用同一目标，只算一个依赖方；
                -- kind 取字典序最小者，保证结果稳定可测。
                SELECT target_id, source_id, min(kind) AS kind
                  FROM refs
                 WHERE target_id IS NOT NULL
                 GROUP BY target_id, source_id
            ),
            enriched AS (
                SELECT deduped.target_id,
                       deduped.source_id,
                       deduped.kind,
                       COALESCE(source_presentation.label, '') AS source_headword,
                       CASE
                           WHEN source.archived_at IS NOT NULL THEN 'archived'
                           WHEN source.current_publication_id IS NOT NULL THEN 'published'
                           ELSE 'draft'
                       END AS source_status
                  FROM deduped
                  JOIN lexicon.entries source ON source.id = deduped.source_id
                  LEFT JOIN lexicon.entry_presentation_projection source_presentation
                    ON source_presentation.entry_id = source.id
                   AND source_presentation.content_schema_version = 3
            ),
            ranked AS (
                SELECT enriched.*,
                       count(*) OVER (PARTITION BY target_id) AS total,
                       row_number() OVER (
                           PARTITION BY target_id
                           ORDER BY source_headword, source_id
                       ) AS position
                  FROM enriched
            )
            SELECT target_id, source_id, kind, source_headword, source_status, total
              FROM ranked
             WHERE position <= 5
             ORDER BY target_id, position
            "#,
        )
        .bind(entry_ids)
        .fetch_all(&self.pool)
        .await
        .map_err(LexiconRepositoryError::Database)
    }
}
