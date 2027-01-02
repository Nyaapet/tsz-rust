# 词表多题型阶段练习 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 将一次词表多题型练习改为固定题型阶段队列，每个阶段结束后生成总结并由用户确认进入下一阶段。

**Architecture:** 后端在 `skill_v1` run 上增加持久化 phase 记录，启动时按固定题型顺序为同一冻结词目标生成独立阶段。答题事务校验当前 phase，最后一题把 phase 置为 `awaiting_summary`，继续接口再激活下一非空 phase。Web 仅消费 active phase 和 phase summary，不自行推断题型边界。

**Tech Stack:** Rust 2024、Axum、SQLx/PostgreSQL、utoipa、Next.js、React、TypeScript、Vitest。

**Spec:** `docs/features/phase-practice-scheduler/README.md`

## Global Constraints

- 阶段顺序固定为 `follow_along`、`single_choice`、`dictation`、`multi_select`、`translation`。
- 当前阶段之外的题目不能被提交或返回给客户端。
- 题型为空时跳过，所有题型为空时拒绝启动。
- 阶段总结必须由后端事务生成并可在刷新后恢复。
- `snake_case` wire 字段与 Rust OpenAPI 保持一致。
- 不引入旧混排算法的兼容分支。

## Review Focus

- 题型配置顺序与服务端固定顺序不一致时仍按固定顺序执行，测试 `canonical_phase_order_ignores_input_order`。
- 某题型无可用题目时不创建可见阶段，测试 `empty_type_is_skipped_without_empty_summary`。
- 阶段最后一题提交后不能直接暴露下一阶段，测试 `last_answer_enters_summary_state`。
- future/past phase 题目不能提交，测试 `answer_rejects_non_active_phase_question`。
- 刷新或重复请求保持阶段总结与幂等结果，测试 `phase_transition_is_idempotent`。

---

### Task 1: 后端阶段模型与调度纯逻辑

**Files:**
- Create: `src/learning_tasks/skills/phases.rs`
- Modify: `src/learning_tasks/skills/mod.rs`
- Modify: `src/learning_tasks/skills/schedule.rs`
- Test: `src/learning_tasks/skills/phases.rs` and `tests/learning_plans/skills.rs`

**Interfaces:**
- Produces `PhaseKind`, `PHASE_ORDER`, `canonical_phase_order`, `PhasePlan` and deterministic per-phase selection helpers for later materialization.

- [ ] Write failing unit tests for fixed order, duplicate removal, empty phase omission and same-scope phase selection.
- [ ] Run `cargo test --lib learning_tasks::skills::phases` and observe the expected missing-symbol failures.
- [ ] Implement the phase types and replace `select_batch` interleaving with one-kind-per-phase selection. Keep due/new eligibility decisions, but remove cross-kind interleave, per-word cross-kind cap and 10-item group slicing.
- [ ] Run the focused unit tests and verify they pass.

### Task 2: 数据库阶段状态与 run 物化

**Files:**
- Create: `migrations/20270102090000_learning_run_phases.up.sql`
- Create: `migrations/20270102090000_learning_run_phases.down.sql`
- Modify: `src/learning_tasks/plans/runs.rs`
- Modify: `src/learning_tasks/plans/insert_questions.sql`
- Modify: `src/learning_tasks/repository.rs`
- Test: `tests/learning_runs_handler.rs` and `tests/learning_plans/skills.rs`

**Interfaces:**
- Produces `learning_run_phases` rows and `phase_id`/`phase_index` on `learning_questions`.
- Adds run fields `active_phase_index` and `phase_state` used by answer and transition handlers.

- [ ] Add migration tests or schema assertions for phase uniqueness, status constraints, question phase foreign keys and active-phase index.
- [ ] Run the focused migration/schema tests and observe failures before implementation.
- [ ] Add phase rows during skill run creation in `PHASE_ORDER`, materialize only each phase’s questions under its phase id, and mark zero-question types skipped.
- [ ] Update repository queries so question pages expose only the active phase and run views include phase metadata.
- [ ] Run focused integration tests and verify phase rows and question ordering.

### Task 3: 答题与阶段切换 API

**Files:**
- Modify: `src/learning_tasks/dto.rs`
- Modify: `src/learning_tasks/handler.rs`
- Modify: `src/learning_tasks/service/answers.rs`
- Modify: `src/learning_tasks/service.rs`
- Modify: `src/learning_tasks/plans/handler.rs`
- Test: `tests/learning_runs_handler.rs`, `tests/learning_plans/dictation.rs`, `tests/learning_plans/skills.rs`

**Interfaces:**
- Adds `LearningPhase`, `LearningPhaseSummary`, `LearningPhaseState` and `LearningPhaseTransitionReceipt`.
- Adds `POST /api/v1/me/learning-runs/{id}/phases/{phase_id}/continue`.
- Answer receipts include `phase_completed`, `phase_summary` and `next_phase`.

- [ ] Write failing tests for current-phase enforcement, last-answer summary state, skipped types and idempotent continue.
- [ ] Run the focused handler tests and observe the missing phase behavior.
- [ ] Implement row locking, answer phase validation, atomic phase summary aggregation and transition endpoint. Keep translation’s internal steps within its phase.
- [ ] Run focused handler tests and verify state transitions and Problem Details.

### Task 4: 后端契约、OpenAPI 与回归

**Files:**
- Modify: `docs/openapi.json`
- Modify: `tests/learning_tasks_schema.rs`
- Modify: `tests/learning_plans/mod.rs`
- Modify: `.github` test inventory only if a new target is added

- [ ] Add exact JSON contract assertions for phase fields, phase summary and continue response.
- [ ] Export OpenAPI from the changed backend and update the checked-in document.
- [ ] Run `cargo fmt --check`, affected Rust tests, `cargo clippy --all-targets --all-features -- -D warnings` and the repository contract checks.

### Task 5: Web 类型、API 客户端和阶段状态

**Files:**
- Modify: `packages/types/src/learning-tasks.ts`
- Modify: `packages/types/src/learning-plans.ts`
- Modify: `packages/api-client/src/learning-tasks.ts`
- Modify: `packages/api-client/src/learning-plans.ts`
- Modify: `apps/web/src/features/task/components/plan-api.ts`
- Test: corresponding contract and plan API tests

- [ ] Add failing type and client tests for phase metadata and continue endpoint.
- [ ] Run focused Vitest tests and observe missing fields/endpoint failures.
- [ ] Implement wire types, runtime validation and phase continue request using the backend contract.
- [ ] Run the focused client tests and verify strict response validation.

### Task 6: Web 练习页与阶段总结

**Files:**
- Modify: `apps/web/src/features/task/components/LearningTasks.tsx`
- Modify: `apps/web/src/features/task/components/LearningPlanCreator.tsx`
- Modify: `apps/web/src/features/task/components/PracticeReadinessPreview.tsx`
- Modify: `apps/web/src/i18n/messages/task.ts`
- Test: `apps/web/src/features/task/components/LearningTasks.test.tsx`
- Test: `apps/web/src/features/task/components/LearningPlanCreator.test.tsx`

- [ ] Write failing component tests for phase indicator, summary gate, skip behavior, refresh resume and continue action.
- [ ] Run focused component tests and observe current whole-run-only summary behavior.
- [ ] Render active phase progress, phase summary card and continue button. Remove group-index-driven boundaries and use server phase metadata.
- [ ] Run focused component tests and verify the five-type sequence.

### Task 7: 全量验证与跨仓验收

- [ ] Run backend formatting, clippy, affected integration tests, migration/schema checks and OpenAPI contract checks.
- [ ] Run Web formatting, lint, typecheck and affected Vitest tests.
- [ ] Run the full repository test commands where the changed packages require them.
- [ ] Verify a real isolated wordlist flow with follow-along, single-choice, dictation, multi-select and translation, including a missing-type skip and resume from summary.
- [ ] Re-read the spec, inspect both worktree diffs and report any unverified environment or deployment items.
