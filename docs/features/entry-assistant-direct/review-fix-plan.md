# 词条助手直连审查修复方案

**目标**　覆盖本轮 15 项重要发现。防止重复付费和丢失复核证据，恢复明确未发送的尝试，使合法的大词条能完成有词义语境的例句翻译。

**设计**　以首次 HTTP 请求写入和完整供应商响应为界，跟踪同一尝试的发送证据。用现有运行回执、复核批次及调用账本完成有界、可重放的结算。复核内部主键按测试范围隔离，翻译仅传当前待译例句及其消歧语境。

**技术栈**　Python 3.13、FastAPI、HTTPX 0.28.1、httpcore 1.0.9、SQLAlchemy、PostgreSQL、Alembic、Rust、Axum、SQLx。

**依据**　[直连主计划](plan.md) · [复核契约 v2](review-contract.md)。基线为 Agent `2203cd5`、Rust `5a8d768` 加两边任务 checkout 的当前未提交差异。审查风险已按源码核对，本文的回归用例待实施时复现。

## 范围与不变量

- 继续使用 `deepseek-api-v1` 和现有直连路由。生成以原 `run_id` 为准，复核以原 `attempt_id` 为准。外部 `review_key`、`batch_key`、账本 DTO 和草稿发布门保持原契约。
- 保持每次模型输入 64 KiB、每次输出上限 2400 token、响应上限 256 KiB、每个生成运行最多 16 次、输入累计 512 KiB、输出预留累计 38,400 token。预算预留与实际费用分别记账。证实未发送时费用结零，已预留的运行配额沿用现有口径。
- 生成工作期限 43 秒、复核 40 秒、Rust 调用期限 46 秒。网络与准备阶段继续受原期限约束。已取得的响应或未发送证据进入独立的有界结算；Rust 到期后沿现有规则重放原请求。
- 原版板块生成、其他模型入口和浏览器 DTO 维持现有行为。两仓测试使用任务独占的本地数据库及假供应商。本文是修复计划。

## 1. 保护复核数据和回退路径

**文件**　Agent `migrations/versions/0012_example_review_v2.py`、`src/tsz_agent/supervisor/example_review_store.py`、`deploy/README.md`、`docs/integration.md`、`tests/test_example_review_v2.py`。

- [ ] **降级竞态。** 在读已留存证据前，按 `batches → items` 顺序取得两张表的 `ACCESS EXCLUSIVE` 锁。在同一 PostgreSQL 迁移事务内以 `READ COMMITTED` 检查两表，只有两表都空才删表。任何持锁后读到的证据都使降级失败并保留原 revision。两连接回归让写事务先插入并暂停，确认降级等待，随后提交写事务，断言降级拒绝、两表及原尝试关联完整。另验空库回退到 `0011_shared_lexicon_candidates` 后可再次升级。
- [ ] **范围隔离。** 批次和项目采用 `(scope_key, key)` 内部主键。无 `test_run` 用空字符串表示正式范围，有 `test_run` 则使用已校验的原值。保留 `test_run` 及索引供清理，并约束其与 `scope_key` 一致。`reserve`、`_items`、`begin_dispatch`、`stop_before_send`、`finish`、`read_results` 全部用同一范围，费用对账和重放仍用全局唯一尝试 UUID。全局过期扫描按范围、键和既有尝试 ID 锁序处理。测试用相同批次键和项目键覆盖正式范围、测试 A、测试 B，分别恢复、换批和读取状态。同一范围同键异内容仍返回 `409`，跨范围的 `attempt_id` 不能用于恢复。
- [ ] **迁移沿革与操作说明。** 当前工作区的 `0012` 尚未跟踪，现有记录只记载本地验证。实施前从发布记录确认该 revision 是否已分发。未分发则在 `0012` 中完成主键、约束和降级保护，已分发则新增迁移，回填现有范围，保留所有批次、项目和账本关联，并验证兼容性或阻止有损降级。更新清理说明，以精确 `test_run`、范围内完整项目键及账本尝试 UUID 核对引用。
- [ ] **旧版启动。** 手工回退说明要求先关闭直连入口、停止相关写入及配套任务，并确认回退目标的 Rust 行为。启动 `0011` 对应的旧 API 和 worker 前清除 `TSZ_AGENT_ENTRY_ASSISTANT_MODEL=deepseek-flash`，或恢复目标版本明确认可的原值。用旧版设置解析器与合成环境验证保留新枚举会失败，修正后可加载配置。空库回退另核对 API 与 worker 就绪。证据保护拦截时按原 revision 保留数据。

## 2. 定义直连网关的发送和响应边界

**文件**　Agent `src/tsz_agent/supervisor/gateway.py`、`tests/test_entry_assistant_review.py`、`tests/test_example_review_v2.py`、`tests/test_supervisor.py`。

| 直连观测 | 账本与调用方结果 |
| --- | --- |
| 请求构造失败、在首次 HTTP 写入前断开、可证明未取得连接 | 对已预留的尝试幂等记零。生成返回可重试的明确失败，复核允许按原尝试显式恢复一次。 |
| 已进入可能写入阶段，遇到写入或读取失败、正文不完整、无有效执行回执的代理 `502` 等 | 保留未知用量及原调用 ID。生成返回 `result_unknown`，复核返回 `unknown`。同一未确认任务禁止再派发。 |
| 取得可信供应商回执 | 保存模型身份与已知用量。有效输出进入候选或判定校验，结束原因、身份或内容不合规则保留已知用量和失败原因。缺失费用保持 `null`。 |

- [ ] **TLS 与凭据。** `_verify_tls()` 对非空 `SSL_CERT_FILE` 仅加载该文件，其次才选非空 `SSL_CERT_DIR`，两者均空则走默认验证。选型时校验 `DEEPSEEK_API_KEY` 符合 Bearer token 语法，覆盖非 ASCII、空白、控制字符与非法头值。由请求构造引发且可证明未写入的失败也走未发送分支。使用两套独立测试 CA 验证文件优先、目录后备及缺失文件的失败行为。非法凭据回归断言零预留、零模型请求，响应与日志无凭据。
- [ ] **首次写入。** `complete_entry_assistant` 接收调用方的 `disconnected` 和本次尝试的发送记录。沿用无代理、无重定向的 HTTP/1.1 直连，经锁定版本的 httpcore `send_request_headers.started` trace 在连接与 TLS 就绪后执行最后一次断连检查，通过后立即将尝试计为可能发送。HTTPX 的普通 request hook 早于建连，无法覆盖这次断连。用可控的真实 HTTPX transport 在建连或 TLS 后释放屏障，断言两条入口收到断连时服务端收到零个 POST。首次写入后断连的对照保留未知费用。依赖升级时让同一测试核实 trace 行为。
- [ ] **响应归类。** 用明确的未发送、结果未知、已取得回执区分状态，取消时保留网关已经观测到的阶段。HTTP 状态和 `response_received` 单独记录为观测，裸 `429`、`502`、其他无可信执行回执的异常响应均无未计费证明。回归用已接收 POST 后返回 `502` 的假代理，断言生成和复核保留未知用量，重放没有第二个 POST。继续覆盖可信用量下的模型不符、非正常结束及无效输出。
- [ ] **读取先于清理。** 在受限的原始流读取到协议确认的 EOF 后同步解析并交接结果或失败证据。锁定的 HTTPX `aiter_bytes()`/`aiter_raw()` 可能在迭代退出前等待 `aclose()`，实现应使用可分离读取与关闭的流接口，并测试该边界。保持 256 KiB 上限、仅 `identity` 编码和严格 JSON 规则。阻塞流关闭和客户端关闭分别注入取消，断言完整结果可结算。截断正文、无效编码及超限正文仍按可证实程度处理。清理有界，失败只记脱敏故障信息。

## 3. 保住尝试 ID、结果和可恢复状态

**文件**　Agent `src/tsz_agent/supervisor/{gateway,runtime,workflow,example_review,example_review_store}.py`、必要时 `src/tsz_agent/storage.py`。测试 `tests/test_entry_assistant_budget.py`、`tests/test_example_review_v2.py`、`tests/test_supervisor.py`。Rust 验收入口为 `tests/lexicon_next/assistant_tasks.rs` 及复核集成测试。

- [ ] **预留和提交取消。** 生成在 `reserve_paid_call` 事务前生成并保留调用 UUID，事务使用同一个 UUID 写入账本和运行回执。复核在已知预留后持有原 `attempt_id` 和项目键，并在进入 `begin_dispatch` 前登记这次状态转换的所有权。提交回执被取消时，完成或核查原事务，用新事务确认该尝试是否存在及是否仍归本次处理。确认尚未进入写入边界且预留已提交时结零。数据库已回滚时不创建补偿账本行。故障注入在提交成功后、函数返回前触发取消，覆盖生成预留和复核 `begin_dispatch` 两条路径，断言零 POST、无虚假未知费用。
- [ ] **未发送补偿可收敛。** 两条路径将未发送证据交给有界结算任务，同一调用 ID 可安全重试。复核用现有批次 `attempts` 保留未发送结算意图，先写批次再取得项目锁。生成用运行 `receipts` 保留对应调用的结算意图。持有原范围和 `attempt_id` 时，`stop_before_send` 可将同一尝试的 `dispatching` 或已经过期的 `unknown` 原子改为 `not_sent` 并结零。已有成功、已观察失败或后继尝试不得覆盖。首次结算等锁超时时走脱敏的 `503`，原调用的结算任务有界重试；已落库意图可由原请求重放或现有账本对账入口继续。复核状态查询继续只读。测试首次等待超时后释放锁、重放先将项目标为未知、第一次结算实际已提交却丢失回执，均断言最终一笔零费用、一次恢复资格、零隐式派发。
- [ ] **生成结果与账本。** 将 43 秒期限放在准备与供应商操作上。取得完整输出后，将校验所需的结果和用量交给原运行的独立结算；在运行行锁下原子保存候选、步骤状态和账本用量，或先在现有运行回执写下可重放的同调用结算意图。中间辅助请求单独保存已知回执，只有最终板块结果通过校验才标记该板块完成。`runtime.claim` 遇到有待结算依据的同一尝试时，先收敛该结果，再判断过期；`finish` 绑定同一步骤认领及调用 UUID。结算重放校验既有记录和提交指纹，已成功的同一结算直接读取，冲突拒绝。测试第 43 秒前后跨界、首次结算回滚、提交成功后丢失回执及并发重放，断言候选可按原 `run_id` 回读、已知 token 保留、供应商只收到原调用。
- [ ] **复核结果与账本。** 用同样的有界结算边界交接完整判定和用量，复用 `rows.finish` 的原子写入，提交前失败可凭原尝试重放结算。将结算意图记录在范围内的同一批次尝试下。对 `finish` 和 `stop_before_send` 统一错误映射。测试关闭响应时取消、结算锁首次超时、提交后丢失确认，断言逐项判定与账本一致且重放无额外 POST。
- [ ] **期限分类。** 将词典锁或资料准备超时，以及可证明尚未发送的调用，返回 Rust 现有可重试的生成失败，使用 Agent 内部原因区分准备超时和未发送。只有确有可能已发且结果缺失的步骤返回 `result_unknown`。用多调用的 `equivalents` 覆盖先收到了一个回执、随后在第二次请求准备或写入时到期的差异。前一个调用的结果和用量不得覆盖，结算重试不再次请求模型。Rust 集成断言准备超时后可按现有编辑者重试规则推进，未知终态重试返回 `409`，HTTP 断开导致 Rust 尚未收到终态时只重放原 `run_id`。

结算任务建议首次事务和一次短暂重试各有 5 秒上限。已有落库意图优先用于原尝试收敛。结算仍在进行时，原运行或尝试保持在途，且已有可靠结果的尝试不会被过期重放提前终结。数据库持续不可用或进程在证据落库前退出时，只能保留最后一次可靠状态及原预留，由原请求或既有复核流程核对。此时继续遵守未知调用不得盲目重发。

## 4. 缩减翻译输入并保留关联词义

**文件**　Agent `src/tsz_agent/supervisor/{lexicon,workflow}.py`、`tests/test_supervisor.py`、`docs/openapi.json`。Rust `src/lexicon_next/{assistant_draft,assistant_tasks,generation}.rs`、`tests/lexicon_next/assistant_tasks.rs`。

- [ ] **索引与最小上下文。** 直连 `translations` 的模型上下文仅保留目标词、目标/媒介地区、原序例句、紧凑的关联词义及例句到词义索引。去除 `catalog`、`entry_pos` 与整段来源，翻译的专用指令引用关联词义消歧。生成例句用 `Example.sense` 关联当前 `sense_list`。已有待译例句由 Rust 从同一份已保存基线，按 `untranslated()` 的顺序和 `sense.sentence_ids` 提供关联。复用 `origins()` 的词义顺序。缺关联时仅提供能放入预算的参考词义，不将它虚构成关联。禁止按句子文本关联，避免同一句在不同词义下串位。
- [ ] **兼容请求。** Agent `Scope` 增加可选 `example_sense_hints`，载荷为 `[{example: <原例句零基索引>, senses: [<scope.senses 零基索引>]}]`。限制最多 50 个例句映射和每项最多 80 个词义索引，拒绝重复或越界索引。空字段在序列化时省略以保持历史运行指纹。Rust 仅在新建助手服务间 `agent_request` 时生成非空映射，保留既有持久化请求原样重放。翻译回执继续使用 `[已有待译例句, 新候选例句]` 的原零基顺序。
- [ ] **字节和效果回归。** 用实际 UTF-8 序列化计算 64 KiB。按关联词义复用短释义、去掉可省略的参考材料，保持待译原文、关联索引及例句顺序完整。需用的词义语境和例句仍无法装入预算时，派发前返回 `entry_assistant_input_limit`。覆盖本轮审查的大词条边界、中文多字节释义、同文本不同词义、已有及新增例句混排。以 `bass` 的「低音／鲈鱼」验证对应例句只得到正确的关联提示，模拟完整十板块运行最终能生成 Rust 草稿保存计划。验证无待译时零新增模型请求和原有板块翻译行为。
- [ ] **版本组合。** 更新 Agent 原生 OpenAPI。旧 Rust → 新 Agent 验证缺省字段及历史运行指纹。新 Rust → 新 Agent 验证关联提示、原请求重放及正常保存。新 Rust 的非空提示会被旧 Agent 的 `extra="forbid"` 拒绝，保持原有关闭期间先 Agent 后 Rust 的发布顺序，回退时成对切换或维持功能关闭。用带非空提示的反向错配请求验证拒绝发生在模型调用及草稿写入前，且无免费回退。

## 5. 实施顺序与验收

1. 先做任务 1，验证库结构和回退。任务 2 固定网关观测边界，任务 3 依赖其结果完成两条调用链的结算。任务 4 的输入投影可单独实施，最后与前三项一起验证完整任务。
2. 每项先固定现有失败。用 `asyncio.Event`、可控的流与两个 PostgreSQL 会话触发指定竞态，检查请求计数、候选/判定、账本用量及权限恢复。避免依靠实际等待 40 秒或 43 秒触发测试。
3. Agent 定向执行 `uv run --locked pytest -q tests/test_entry_assistant_budget.py tests/test_entry_assistant_review.py tests/test_example_review_v2.py tests/test_supervisor.py`。用任务独占的 loopback `tsz_agent_test` 验证上行、空库下行、并发降级拦截和 `alembic check`。随后执行仓库 CI 中的 Ruff、mypy、完整 pytest、`uv run --locked python -m tsz_agent.export_openapi --check` 和构建。迁移和测试分别使用 `TSZ_AGENT_DATABASE_URL` 与 `TEST_DATABASE_URL`。
4. Rust 定向执行 `SQLX_OFFLINE=true cargo test --locked --test lexicon_next assistant_tasks::` 及例句复核集成测试，再执行受影响的格式、Clippy 与 OpenAPI 检查。两仓执行 `git diff --check`，在受控本地环境走 Rust → Agent → 假供应商并回读原草稿、复核状态与账本。
5. 复审重点核对代理 `502` 不重发、写入前断连结零、完整结果在超时后可回读、降级保留并发提交的复核证据。交付记录分别列出本地检查、隔离数据库、模拟两端和实际未运行项。真实付费模型、测试服迁移与部署各自按原授权范围处理。
