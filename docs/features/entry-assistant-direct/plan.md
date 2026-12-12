# 词条助手直连 DeepSeek 实施计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 仅让词条助手和例句复核使用现有 DeepSeek API，不再调用免费模型。

**Architecture:** Agent 固定执行配置、持久化调用预留和回执；Rust 固定任务配置、校验回执并保留现有草稿安全边界。用独立的服务间直连路由隔离新旧版本。

**Tech Stack:** FastAPI、Python 3.13、现有 AsyncOpenAI 客户端、SQLAlchemy、PostgreSQL、Axum、SQLx。

**Spec:** 本文件的「已批准设计」；本次会话中确认的范围。

本轮 15 项重要审查发现见[直连审查修复方案](review-fix-plan.md)。

## Global Constraints

- 只改 Agent 和 Rust 的词条助手、例句复核。不改普通智能词库、其他 AI 入口、前端接口或公共模型选择。
- 使用现有 DeepSeek 服务商配置；不回退 OpenCode 免费档，不将模型或额度选择权交给浏览器。不输出密钥、凭据或原始供应商异常。
- 旧任务不静默换模型或自动重跑。失败保留草稿。付费请求发送前扣减预算，超时或结果未知不退还已预留额度。
- 默认复用现有 Rust 任务与 Agent 回执存储。若证明不能安全复用，先说明缺口，不自行新增或执行迁移。
- 本阶段只做本地实现和验证。不提交、不推送、不部署，不运行真实付费模型或连接共享业务数据库。

## 已批准设计

让 Agent 使用已有 DeepSeek API 客户端，保持严格 JSON、原有内容校验和安全草稿回写。Rust 不再依赖供应商实际模型名，但新任务固定一种服务间执行配置，实际调用模型及用量由 Agent 记账。后续更换执行配置只影响新任务；旧任务在配置不匹配时明确停止，不混用模型。先确认新旧组合，再按 Agent → Rust 的顺序准备发布，功能启用和真实联调另行安排。

现状：Agent `gateway.py` 已有直连客户端（无 SDK 自动重试，输出限制 2400 token），但词条助手及复核的模型选择只接受 OpenCode 免费档。Rust 的 `assistant_tasks.rs` 与 `example_review_agent.rs` 当前都使用该免费档常量。Agent `runtime.py` 有现成的行锁、指纹和 JSONB 回执；它按阶段预留，不能直接当成实际供应商调用的次数上限。

**选择理由：** 不采用两仓硬编码 DeepSeek 模型名，避免未来模型别名或返回名变化再改 Rust；不抽象通用模型路由。新增直连路由、复用已有执行记录，避免旧 Agent 忽略一个未知头后意外走免费入口。

| 仓库 | 任务 checkout | 基线 |
|---|---|---|
| Agent | `.worktrees/backend/entry-assistant-direct-agent`，`codex/entry-assistant-direct` | `2203cd553aa507ca53c393518b8fab537d9d26a1` |
| Rust | `.worktrees/backend/entry-assistant-direct-rust`，`codex/entry-assistant-direct` | `5a8d768d0609b4ae3a186809b012b1b69ae96a31` |

## Review Focus

- 旧 Agent 不认识新路由：新 Rust 最多收到不可用，不尝试旧免费路由；旧 Rust 请求候选 Agent 时，旧入口明确返回不可用（任务 1、3）。
- 预算扣减与供应商调用之间取消、超时或重复请求：不能释放已扣额度或重发同一未知调用（任务 2）。
- 模型配置或执行协议变更后恢复旧运行：必须在下一次供应商调用前拒绝，且不触发隐式重开运行（任务 2、3）。
- 回执绑定错运行、错误执行配置、越界或重复例句编号：不能触发任何草稿回写（任务 3）。
- 候选重用并不等于本次消耗：区分历史用量、已知本次用量、未知用量（任务 2）。

### Task 1: Agent 直连路由与有限回执

**文件：** Agent `src/tsz_agent/config.py`、`src/tsz_agent/api/supervisor.py`、`src/tsz_agent/supervisor/gateway.py`、`src/tsz_agent/supervisor/example_review.py`；测试 `tests/test_entry_assistant_review.py`、`tests/test_supervisor.py`。

**接口：** 在服务鉴权路由下增加 `POST /v2/lexicon/entry-assistant/direct/advance` 和 `POST /v2/lexicon/entry-assistant/direct/review-examples`；沿用请求体，携带 `X-TSZ-Entry-Assistant-Profile: deepseek-api-v1`，成功回执也携带同名头。直连复核响应保留 `model` 为真实模型与 `checks` 为现有严格结果形状；`advance` 继续以正文 `run_id` 关联原运行。现有两条旧路径不能触发免费请求，返回 `503 entry_assistant_model_unavailable`。其他路由不改。

- [ ] 编写 `test_direct_review_uses_configured_deepseek_without_fallback`，用 MockTransport 断言一条合法复核只命中已配置的 DeepSeek 客户端一次、成功回执头为 `deepseek-api-v1`、模型与用量来自响应。覆盖缺配置、错误配置、非法 JSON/重复键：供应商不发生回退调用，返回明确 503。另测旧路径和错误 profile 均零供应商调用。
- [ ] 先跑 `uv run --locked pytest -q tests/test_entry_assistant_review.py`，确认针对新路由的断言失败，而不是测试环境或导入失败。
- [ ] 复用现有直连客户端，不引入新供应商抽象。允许现有 `TSZ_AGENT_ENTRY_ASSISTANT_MODEL` 配置选择直连支持的 `deepseek-flash`，默认关闭；禁止免费值启动直连，必须同时有已配置的 DeepSeek API 和 `supervisor_enabled`。直连专用包装保留严格 JSON 与无自动重试行为。真实响应 `model` 可记录供应商的别名，但只有 Agent 认定属于本配置的模型标识才返回成功。
- [ ] 重跑同一测试；可用的认证、旧路径和普通智能词库回归均通过。

### Task 2: Agent 运行级配置固定与请求前预算

**文件：** Agent `src/tsz_agent/supervisor/workflow.py`、`runtime.py`、`gateway.py`、`example_review.py`；测试 `tests/test_supervisor.py`、`tests/test_entry_assistant_review.py`。

**接口：** `workflow.advance` 的直连模式将 profile、配置模型、受信服务端点指纹和协议版本纳入现有运行指纹；复用 `SupervisorRun.receipts` 的阶段回执保存实际调用计数和预留用量。每个词条运行最多发出 16 次付费请求，每次入参最多 64 KiB UTF-8 序列化模型输入，输出沿用 2400 token 上限，另对整个词条运行累计预留输入、输出。单次独立例句复核最多 1 个模型请求，沿用每批最多 12 项，不自动重试；Rust 助手若触发复核，按已有发布检查去重，不允许在轮询中重复发相同批次。上述是请求量限额，不把输入字节伪报为实际 token 或金额。

- [ ] 增加 `test_direct_assistant_budget_survives_replay_and_unknown_result`，断言耗尽时实际网络调用数不增长、同 run 并发推进不双扣、超时后预留仍计入、更换配置后同 run 请求在网络前失败。增加缓存复用用量为零、普通词库不受直连预算限制的对照。
- [ ] 在任务独占、loopback 的 `tsz_agent_test` 库运行 `uv run --locked pytest -q tests/test_supervisor.py -k 'direct_assistant or entry_assistant'`，确认新行为的红灯；无隔离库时不连接任何共享库。
- [ ] 在每个实际调用边界以现有运行行锁扣减并持久化，保留阶段累计值跨 claim/finish；对重入、语法修复与辅助推理都走同一扣减，不能只在单次 advance 入口计数。预算耗尽给出明确失败，取消与未确认结果不重复调用。使用既有 `run_scope_changed` 管理配置变化，避免把旧候选和直连候选互相复用。
- [ ] 重跑定向测试，核对旧功能的用量回执格式没变，并用模型 mock 证明无真实请求。

### Task 3: Rust 切换并校验新回执

**文件：** Rust `src/lexicon_next/assistant_tasks.rs`、`example_review_agent.rs`；测试 `tests/lexicon_next/assistant_tasks.rs`、`tests/lexicon_next/publications.rs` 及对应现有模块内测试。

**接口：** 新建任务持久化 `deepseek-api-v1` 作为执行配置标识；保留已有 `model` 存储列，不改浏览器 DTO。两条调用仅命中直连路径并要求匹配的 profile 响应头。继续校验 advance 的 `run_id`、例句复核的项数/索引/无重复，以及所有业务版本校验。供应商 `model` 由 Agent 校验并记录，Rust 要求非空，不硬编码供应商别名。

- [ ] 增加 `assistant_rejects_wrong_profile_and_never_falls_back` 与 `example_review_rejects_mismatched_receipt`：模拟旧 Agent 的 404、缺头/错头、错 `run_id`、重复或越界索引，断言旧路由请求为零、草稿不变。测试旧任务 `opencode/opencode/deepseek-v4.1-flash-free` 不进入新模型调用、不静默续跑；测试正常直连回执通过并回读同一草稿。
- [ ] 运行 `SQLX_OFFLINE=true cargo test --locked --test lexicon_next assistant_tasks::`，有项目认可的独占测试库才运行 SQLx 集成测试。写纯回执校验单测作为无需数据库的补充。
- [ ] 两个调用点改用新路径和固定 profile 并在解析/回写前验证回执。调整旧任务检测与同 run 恢复分支，不因 profile/配置冲突自动创建新付费 run。保留脱敏故障回执和现有并发/重试保护，不动发布状态或权限。
- [ ] 复跑定向测试，给出正常路径和旧任务保留草稿的证据。

### Task 4: 原生契约与交付核验

- [ ] Agent 运行 `uv run --locked python -m tsz_agent.export_openapi --help` 核对导出入口，按原生命令更新 `docs/openapi.json`，再运行 `uv run --locked python -m tsz_agent.export_openapi --check`。补充 `docs/integration.md` 的直连路由、配置、预算与旧版本行为，不重复主方案。
- [ ] Rust 跑 `cargo fmt --all -- --check` 和受影响的 Clippy/测试；运行 `SQLX_OFFLINE=true cargo run --locked --all-features --bin export_openapi` 核对公开契约无意外变化。不改前端消费者。两仓跑 `git diff --check`，复核新旧组合与没有免费回退。
- [ ] 分别报告代码验证、模拟、数据库测试的通过/失败/跳过。仅记录未来联调条件：功能关闭时先上 Agent、后上 Rust；核实测试批次清理、在途任务和付费预算后再启用。当前阶段不部署、不改服务器开关或启动现网流程。

## 本地验证结果

- Agent 完整测试：584 通过、4 跳过（未设置 OpenCode 离线原生测试二进制）。此后补对旧直连前路径禁止调用的断言，定向 3 项通过。Ruff、mypy、OpenAPI 检查通过。
- Rust `lexicon_next`：144 通过。受影响目标 Clippy、格式及原生 OpenAPI 导出通过，公开契约、SQLx 缓存和迁移文件无差异。
- 合成模型传输与独占 PostgreSQL/Redis 验证；临时实例和数据已清理。未提交、推送、部署或调用真实模型。
- 新旧过渡：旧 Agent 不识别新路由；新 Agent 对旧助手路由返回不可用，不发免费请求。旧助手任务保留草稿，不以新模型悄悄续跑。联调和定向清理仍需上线前另行取证。

## 交付前审查修复

这部分记录第一次修复。后续以 [跨仓例句复核契约 v2](review-contract.md) 为准；下方测试不是 v2 的验证结果。

- Rust 例句复核以 profile、检查项键和当前版本派生批次头。按 UTF-8 字节分批，单项超限返回可定位的输入错误。Agent 持久化批次和账本预留，成功可以重放，未知保持阻断，不能换键重发同一批次。
- 生成运行与复核都在模型派发前预留可追踪账本记录，逐次结算已知消耗；私下记录供应商报告模型，不改变公开账本 DTO。耗尽、断开及终态失败时停止继续派发。
- 直连仅访问受限 URL，无代理、重定向或 SDK 环境头覆盖；限制正文、拒绝额外压缩和异常响应。预检与发送共用 UTF-8 序列化规则。
- 未配置真实模型额度，不执行付费联调；上线前仍需核对两侧测试记录清理和实际模型回执。

验证：Agent 591 通过、4 个 OpenCode 原生离线测试跳过；Rust 2 项批次单测、144 项词库集成测试通过。双方静态检查及 OpenAPI 核验通过；未新增迁移，Rust 公开 API 与 Agent 公开账本格式不变。本次临时实例已清理，尚未做新差异的独立交付审查，未提交、推送、部署或调用真实模型。

## v2 实施与本地验证

- Agent 使用 `0012_example_review_v2` 持久化逐项状态及完整批次键。独占库上行、空库回退、重复上行通过；有复核证据时拒绝回退且保留原数据。未在测试环境执行。
- Agent 全套 598 项通过、4 项 OpenCode 原生测试跳过；新增大词条词形投影定向测试另通过。Rust 词库集成 145 项、词库单测 27 项通过，新开始不复用旧任务定向测试另通过。
- 没有改 Rust 迁移与 SQLx 缓存；旧公开账本 DTO 不变。验证后清理了本地任务专用 PostgreSQL、Redis 及数据。
- 两仓 v2 差异未做新一轮独立交付复审。未提交、推送、部署或执行真实付费联调。

## v2 复审后的本地修复

- `alembic check` 使用已注册的复核 ORM，批次保存完整的 `item_keys`。费用预留统一按尝试 ID 顺序结算；未建立连接或确知未发送记零，未知不重发，身份不可信不计价。
- Rust 使用 Agent 的只读逐项状态：终态与未知不抢新项名额，刷新诊断按当前内容重算，旧客户端继续只收约定字段。显式恢复忙碌时不返回假成功，已完成的恢复重放不再收费。
- 并发修订后在有效租约和授权下保留未变项，过期预览仍返回冲突。原样输入超限或结果未知的生成重试不得开启新付费运行。

验证：Agent 全套 603 项通过、4 项缺少 OpenCode 二进制而跳过，交叉过期账本并发回归另通过；`alembic check`、空库升降级和留存证据保护通过。Rust 149 项词库集成和 28 项词库单测通过。测试仅在独占本地数据库和假供应商运行，实例及数据已清理。

## 最后一次独立复审的 P1 修复

- 复核状态接口保持只读。费用查询有界结清证据表明未发送的过期预留，原样刷新不重复结算，仍未知的已派发费用不被归零。
- Rust 继续按修订号校验写入和续跑，但新付费运行的保护按实际业务输入比较。原样保存即使改变修订号及快照，同一任务重试也不派发新调用。
- 本轮不扩大范围处理 P2：翻译板块仍携带过大词形目录的边界；同组确认义务变化时结果可能延迟写回；助手 `needs_attention` 的旧恢复提示可能未刷新。

验证：两项回归先复现（账本未知数 2 应为 1；原样保存后重试 200 应为 409），修复后 Agent 全套 605 通过、4 个 OpenCode 原生离线测试跳过；Rust 助手目标 23 通过。Agent Alembic/OpenAPI 与静态检查、Rust 严格 Clippy 均通过。使用假上游与独占本地库，测试实例及数据已清理。未提交、推送、部署或访问测试服。

## 未确认运行的重试收紧

- 保留原 `run_id`、请求和待核对证据：回执丢失且基线未变可安全续跑；基线变更或终态明确未知时拒绝该任务重试替换为新运行。确定性输入超限按实际模型材料判断。
- 两项回归先复现旧代码错误返回 200，再验证修复后返回 409、没有新任务派发。原 run 续跑回归继续通过。Rust 词库集成 151 通过，格式、严格 Clippy 与原生 OpenAPI 核验通过，无迁移。仅本地假 Agent 和独占库验证，测试实例及数据已清理。

## 超限任务禁止通过重试新开付费运行

- 已确认模型输入超限的任务保持原运行记录。编辑和保存草稿不是超限确认，同一任务的 `/retry` 返回 409；需缩减相关内容后明确发起新任务。
- 新增回归先复现改稿后的 200，再验证 409 且不派发新请求；既有原 run 续跑与未知结果阻断继续通过。Rust 词库集成 152 项通过，严格 Clippy 与格式检查通过；公共契约、SQLx 和迁移无变更。只用本地假 Agent 和独占库，实例与数据已清理。

## 本轮直连审查修复

- 按[修复方案](review-fix-plan.md)保护并发降级、隔离测试范围，并补齐旧版配置回退。直连发送前检查断开；没有可信执行回执的代理错误不允许换运行重发。已知结果与未发送证据按原尝试结算，必要时由请求重放或费用对账继续处理。
- 直连翻译使用关联词义，按字节和行数分批、保留整词例句索引。旧执行配置的待确认助手任务引导到当前草稿的发布检查，既有确认不作废。
- 独立复审的 5 项重要发现已纳入回归。手工回退保持须先停止 API、worker 和调用方的操作前提；并行状态查询与手工降级仍可能发生锁冲突，不会绕过证据保护。
- 验证：Agent 628 项通过，4 项 OpenCode 原生测试缺少 `OPENCODE_TEST_BINARY` 而跳过，Ruff、mypy、Alembic、OpenAPI 和构建通过。Rust 1.98.0 的词库集成 152 项通过，格式和全目标严格 Clippy 通过，公开 OpenAPI 与原快照逐字节一致。已在独占本地库验证空表回退、并发降级保护、旧版 API 和 worker 就绪。此阶段使用假供应商和模拟对接。临时 PostgreSQL、Redis 及数据已清理。

## 隔离双服务 HTTP 联调

- 真实 Rust API 及后台助手通过 HTTP 调用真实 Agent API，只有 DeepSeek 供应商由环回 HTTP 夹具替代。两服务进程限制为仅环回出站，使用任务独占的 PostgreSQL 分库与 Redis；词典资料预置于隔离缓存，不调用外部词典。联调来源为 Agent `2203cd5` 加工作区 `300bf1e60057`、Rust `5a8d768` 加工作区 `996d44c59475`，Rust 运行产物 SHA-256 前缀 `ecf232cacd8e`。
- 25 条已有例句加 1 条生成例句按 24／2 条分两批翻译，假供应商端核对了关联词义，Rust 草稿回读核对全部 26 条译文的配对。52 项复核经 5 次供应商调用完成，模拟不一致译文返回带版本的待确认项，只读轮询和重复预检未再派发。
- 模拟代理 `502` 仅派发一次，Rust 返回结果未知，显式重试返回 `409` 且草稿版本不变。Agent 账本共 17 笔，16 笔的用量和缓存计数与夹具一致，1 笔用量与费用未确认。
- 运行结束已停止联调进程、核验环回监听关闭并清理临时数据。未调用真实模型、语音合成或执行词条发布，未提交、推送或部署。

## 交付前审查的三项定向修复

- 没有可信完成回执或有效用量的 HTTP `200`（例如空 `usage` 或空 `choices`）按未知处理。完整判定即使用量缺失仍可回读，费用保留未知。
- Agent 只读状态标记已落库的待结算复核。Rust 普通预检会重新提交这类项，Agent 从原尝试补结算；仍在真实派发的项不重新提交。已验证补结算成功判定及未发送证据均不重复派发。
- 扩展账本入口按持久结算意图有界补结生成记录，不需要 Rust 重放旧草稿运行。以部分索引筛选待结算运行、跳过正在持锁的运行，沿用原调用 UUID 和既有结算事务。索引纳入尚未分发的 `0012`，本轮独占库上下行与 `alembic check` 通过。
- 验证：Agent 638 项通过、4 项 OpenCode 原生测试因缺少测试二进制跳过；Ruff、mypy、OpenAPI、迁移检查和构建通过。Rust 词库集成 152 项、复核定向 5 项通过，固定工具链的格式与严格 Clippy 通过。独占数据库与 Redis 已清理。
- 此阶段先以假上游、独占数据库和 Rust HTTP 夹具验证新故障路径；随后补跑实际双服务联调，见下节。

## 当前候选双服务故障联调

- 实际候选为 Agent `2203cd5` 加工作区 `22388a949071`、Rust `5a8d768` 加工作区 `f6d020f17d9f`，Rust 运行产物 SHA-256 前缀 `9929c24671fc`。实际 Rust、Agent 服务仅允许环回出站，使用独占 PostgreSQL 分库、Redis 和假供应商。25 条已有例句及 1 条新增例句以 24／2 条分批，关联词义和 26 条草稿译文逐条核对通过。
- 首次 12 项复核持项目行锁，Agent 两次结算超时，Rust 预检返回 `503`。释放后只读状态仍不结算，普通预检结清同一尝试，模型调用数未增长；最后 52 项复核经 5 次模型调用完成。
- 代理 `502`、空 `usage` 的 `200` 和空 `choices` 的 `200` 均各派发一次。Rust 保留未知结果，同任务重试返回 `409`，没有产生第二次调用。
- 单独的生成任务锁住原账本行，结算超时但结算意图已落库。释放锁并改版后 Rust 拒绝重放旧运行；读取 Agent 账本补记原调用的 37／11 token，草稿版本保持不变。总账 20 笔，17 笔可按夹具用量估价，3 笔未知，与假供应商调用数一致。
- 已核对所有联调服务和依赖停止，清理临时数据与脚本。未调用真实模型或语音合成，未发布词条。

## 最终提交审查阻断项修复

- Agent 在 `df31c24` 基线上处理 10 项阻断。派发前数据库确认丢失时按原尝试补记未发送；晚到回执只补结算，不重开过期步骤。已知的部分用量独立写入账本，回退保护待结算生成记录和部分用量。账本跳过锁争用，预检只补结请求中项目的原尝试。仅可信零用量回执可开放一次显式恢复。翻译增加输出空间估计及首批前的总预算检查，合并缓存用量并保留可用的消歧提示。
- Rust 在 `a666085` 基线上处理 9 项阻断。只接受可信范围冲突，预算耗尽不换运行重试。发布预检在锁内核对共享例句版本，封存批次不能写回，清理拒绝有效租约。查看当前确认项不借用发布权限。已读的有效判定不会因后续派发失败或继承义务变动被丢弃，恢复后助手状态只读刷新。状态分片按有界窗口推进，原尝试有持久结算证据才补结，不自动重新付费。
- 验证：Agent 653 项通过，4 项因未配置 OpenCode 原生测试二进制而跳过；迁移升降级、Alembic、Ruff、mypy、原生 OpenAPI 与构建通过。Rust 固定 1.98.0 的定向集成 7 项、最终相关库测试 44 项、完整词库集成 157 项通过；格式、全目标严格 Clippy 和原生 OpenAPI 比对通过。两仓均在独占环境使用假上游；双服务端到端复验见下节。未提交、推送或部署。

## 阻断修复后的隔离双服务联调

- 实际运行 Agent `df31c24` 加工作区 `32b67ae412e8`、Rust `a666085` 加工作区 `213e36a5254a`，Rust 二进制 SHA-256 前缀 `607075b86375`。两端只允许环回出站，使用独占 PostgreSQL 分库、Redis 和假供应商，词典数据预置缓存。
- 26 条例句按 24／2 条分批，关联词义和 Rust 草稿回读逐条匹配。复核锁争用时首次预检返回 `503`；只读轮询不结算，普通预检按原尝试结清 12 项且不重发。全部 52 项共 5 次模型调用。代理 `502`、空 `usage` 的 `200`、空 `choices` 的 `200` 各派发一次，同任务重试均返回 `409`。
- 草稿改版后 Rust 拒绝重放原生成运行，账本按原调用补记 37／11 token，不改新草稿、不再次派发。另用真实 HTTP 并发修改共享例句，在词条版本不变时旧预检仍返回 `409`、不发发布令牌，只保存仍匹配的用法判定。
- 模拟账本共 21 笔：17 笔用量完整且可估价，1 笔保留已知 37 个输入 token 而输出与费用未知，3 笔用量完全未知。与假供应商调用数及用量汇总一致。联调进程、环回监听和临时数据均已清理。未调用真实模型或语音合成，未执行词条发布。
