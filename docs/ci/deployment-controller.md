# 测试服发布控制器：接口、状态与验收边界

## 当前验证状态

`ops/deploy_test.py` 的 `plan/apply/status/resume` 是后端发布与原事务恢复的统一入口，执行步骤以 [部署 runbook](../../.agents/skills/deploy/references/runbook.md) 为准；兼容技能和执行 agent 复用同一流程。本说明解释接口和状态，不维护另一套远端命令。

2026-10-25 阶段 D 已使用精确 main `65c16794c1c51691ccf1bbe862db29fb0d1b4425` 完成 `tshb-test` 的**真实正常发布验收**：候选/正式鉴权、业务持久化、v2 manifest、精确清理和独立复查通过，见[脱敏演练证据](evidence/2026-10-25-stage-d-manual-deployment.json)。本次无新增迁移、未触发恢复、未主动注入故障；**真实回退尚未演练**。后续自动 CD 的实现、授权和当前验收见[任务记录](../features/backend-auto-deploy/README.md)，阅读历史记录不授予额外的数据恢复授权。

阶段 C 的隔离故障/中断测试与阶段 D 的正常真实演练分别说明各自范围；旧记录不是当前候选或现场证明。阶段 B 的制品 manifest、基线采集和迁移证据格式继续复用，原有完整 CI 保留。

## 模块职责

| 模块 | 职责 |
| --- | --- |
| `ops/deploy_test.py` | 校验计划、原子保存 intent/结果、提交远端切换、协调验收和中断恢复 |
| `ops/deployment_transport.py` | GitHub 精确来源门禁、固定 `tshb-test` SSH 传输；工具源码与二进制分别处理 |
| `ops/deployment_host.py` | 远端锁、状态、备份、安装、候选进程、正式服务验收、恢复和清理 |
| `ops/deployment_auth_smoke.py` | 真实 HTTPS/CookieJar 鉴权验收及正式 MainPID/摘要/监听核验 |
| `ops/deployment_business_smoke.py` | 独占合成用户、草稿词表持久化验证、精确清理和只读残留复查 |
| `ops/deployment_manifest.py` | accepted manifest v1/v2 校验、创建和备份恢复 |

## 输入与来源门禁

下载内容放在每次新建的空目录中。工具从受信任源码目录执行，不从下载目录导入 Python 模块。bundle 包含：

| 文件 | 含义 |
| --- | --- |
| `tsz-rust` | GitHub CI 产出的原始 Linux release 二进制 |
| `tsz-rust.manifest.json` | 阶段 B 的制品 manifest，绑定 SHA、tree、CI run、生产 attempt、构建 profile 和二进制摘要 |
| `artifact.json` | GitHub 对精确 artifact ID 返回的元数据 |
| `release-smoke-receipt.json` | 最新成功 verification attempt 的阶段 B 验收回执 |
| `deploy-info.json` | 同一制品在隔离 Linux 环境执行 `deploy-info` 的内嵌迁移清单 |
| `migration-receipt.json` | 存在新增迁移时，针对实际已部署基线的阶段 B 演练回执 |

计划绑定上述文件路径、二进制和回执摘要、工具源码摘要、部署 UUID、已部署基线、完整迁移区间及恢复策略。文件应保留到事务终结，不能在中途替换工具或计划。

GitHub 门禁要求受信工具所在 checkout 为干净 `main`，HEAD/tree 与候选一致；候选必须仍是 GitHub 当前 main。CI 必须是同一仓库 main 的 `push` 或 `workflow_dispatch`，最新精确 run/attempt 已完成且 `success`。门禁重查精确 artifact ID、有效期、来源和最新 smoke 回执原始字节；拒绝 PR 制品、过期制品、失败或未知 CI、旧回执及来源漂移。

生产 attempt 与 verification attempt 分开记录，允许仅重跑失败 smoke 后消费之前已成功构建的制品。部署前另从精确 Git 提交读取迁移 SQL、计算 SHA384，与计划区间对账，避免仅相信下载的 `deploy-info.json`。

## CLI

下面命令均从受信工具 checkout 根目录执行；`--state-dir` 是全局参数，必须放在子命令前。省略时使用 `~/.config/tsz-rust/controller`。

生成计划会访问 GitHub 和测试服的只读基线/预检，不上传文件、不停服、不执行迁移：

```bash
python3 ops/deploy_test.py --state-dir /absolute/state-dir plan --bundle /absolute/bundle --output /absolute/plan.json
```

配套模板与过渡版本已落地时，按[无中断切换记录](../features/backend-graceful-cutover/README.md)验证精确兼容组合，并在 `plan` 子命令后追加 `--overlap-from <当前活动 SHA>`。

有新增迁移时在 `plan` 子命令后追加 `--recovery-policy /absolute/recovery-policy.json`，审批文件格式见“中断与迁移恢复”。`apply` 必须具有本次发布授权；`resume` 须处于原事务恢复授权内：

```bash
python3 ops/deploy_test.py --state-dir /absolute/state-dir apply --plan /absolute/plan.json
```

查看状态只读本地文件，不访问服务器：

```bash
python3 ops/deploy_test.py --state-dir /absolute/state-dir status --deployment-id '<deployment-uuid>'
```

恢复会观察远端并可能停服、清理本次 fixture、回退及重启，属于写操作：

```bash
python3 ops/deploy_test.py --state-dir /absolute/state-dir resume --deployment-id '<deployment-uuid>'
```

`apply`/`resume` 只有结果为 `accepted` 才返回 0；`recovered` 表示发布失败但已恢复旧版本，仍返回 1。`blocked`、`manual_required`、非法计划或未知现场也返回 1。`plan` 成功写入计划或 `status` 成功读取状态均可返回 0，不能将它们的退出码当作发布成功；仍须检查事务状态和实际现场。

## 停服前的配置检查

主机在上传完成并复核基线后，先核对候选文件的 SHA-256，再用服务目录和服务端配置运行候选自身的 `deploy-check-config`。停机发布在停止正式进程之前检查，双槽发布在首次配置备用槽之前检查。此时旧服务仍在运行，尚未对业务库执行新迁移。只读 `plan` 阶段尚未上传候选，无法代替这一步。

该命令复用正式启动的配置解析以及存储、语音、手写、词库 Agent 和翻译评审的本地初始化。它不连接数据库、不执行迁移、不监听端口，也不请求模型。通过检查只表示本地配置可以装配，不代表远端凭据有效或额度充足。预检后若环境文件发生变化，控制器会在启动候选和正式进程前拦截。

为保证候选和 systemd 读取的配置一致，主 `.env` 使用单行 `KEY=value`。含空格的值要整体加引号，注释另起一行。控制器拒绝 `export`、混合引号、反斜杠转义和变量展开。槽位文件必须与控制器生成的模板一致。systemd 不能单独传入、删除或覆盖未经检查的配置项。正式进程启动前会在候选进程退出后再次核对主配置摘要。

检查超时（15 秒）、制品不支持命令或返回内容异常都按失败处理。配置失败时，若旧基线仍匹配，控制器保留旧服务和发布清单，释放本事务的锁并返回 `blocked`。失败原因只记录预定义分类，不回传子进程原始输出。例如 `candidate_config_translation_review_invalid` 表示翻译判定配置无效。检查是否仍指定已退役的服务商、缺少独立密钥或同时指定了互斥的地址和模型。参见 [翻译判定配置](../../.env.example)。修正配置后按正常发布流程重试，无需回滚数据库。

## 阶段进度与测试环境备份

`plan` 记录 baseline、GitHub 来源门与 preflight 的耗时。`apply` 在 stderr 输出 runner 阶段进度和结果，长阶段每 30 秒输出心跳，本地状态的 `timings` 包含传输耗时。停服至正式就绪在 runner 侧记为一个 `cutover`。公网自动 CD 的制品传输单独计时，最多扣除 60 分钟实际传输时间。其余前向步骤共享 15 分钟。手动和私网发布沿用整体 15 分钟前向预算，切换调用携带最后一次 GitHub 门禁后剩余的预算，由主机限制执行时间。超出预算进入既有恢复流程，恢复独立于前向预算。

远端事务的 `cutover.timings` 逐段保存开始、结束、单调时钟耗时和状态。失败记录包含 `failed_phase` 和 `failed_stage`。如果进程在保存失败结果前异常退出，以最后落盘的 `pending` 和未完成的计时项定位。`cutover.milestones` 中的 `formal_stopped` 是确认旧 MainPID 已归零的时间，`formal_listening` 是首次确认新版摘要、进程和监听归属的时间，`formal_ready` 是首次收到符合预期的正式 `/readyz` 响应时间。使用后两者各自的 `monotonic_ns` 减去 `formal_stopped.monotonic_ns`，得到两段主机观测窗口。各记录的 UTC `at` 用于关联 systemd、应用和 nginx 日志。观测点精度取决于主机检查时机。

`tshb-test` 普通兼容发布不等待整库下载或完整恢复，独立备份状态与告警按 [备份规范](../postgresql-backup-restore.md)记录。新增迁移、破坏性副作用或写入格式变化仍需对应写前保护和恢复策略。调度模板属于待安装配置，代码存在不代表异机备份、通知或每周恢复已运行。

## 状态与顺序

本地 `<state-dir>/<deployment-uuid>/state.json` 保存完整 plan、`plan_sha256`、`phase`、`status`、`pending`、`completed`、`mutation_started` 和带时间的事件。JSON 以临时文件、fsync、原子替换持久化，文件权限 0600。每个动作先写 intent，完成后再写结果。

本地事务使用 writer flock；`<state-dir>/active/owner.json` 阻止同一状态目录并发发布。远端使用 `/opt/tsz-rust/deploy.lock` 的 owner、事务目录 `/opt/tsz-rust/deployment-transactions/<deployment-uuid>` 和 operation flock。危险子命令继承 operation 锁 fd，避免调用端消失后恢复流程与仍在执行的动作并行。远端锁同时约束使用其他本地状态目录的调用者。

受控停机切换持有同一 owner 的 operation 锁，从 `stop` 执行到 `formal_start` 完成，中间逐步落盘 `pending` 与 `completed`。本地以 `pending: "cutover"` 记录请求中的状态，在收到结果或恢复观察后记录 `remote_progress`。远端只读检查在锁忙时也能读取最新的原子状态快照。

前向步骤固定为：

1. `backup`：备份旧二进制与 manifest，验证两者一致，fsync 文件与目录后才记录完成。
2. `upload`：接收精确候选并核对 SHA256。
3. `stop`：runner 最后复核 main/CI 和制品，主机在切换锁内复核基线，持久化 mutation 边界后停正式服务。
4. `install`：原子替换二进制，撤掉旧 accepted manifest。
5. `candidate_start`：在 `127.0.0.1:18383` 启动带部署 owner 的 smoke 进程。
6. `candidate_verify`：候选健康、迁移账本与 HTTPS 鉴权验收。
7. `formal_start`：结束候选，启动正式 systemd 服务，确认候选制品的正式 PID、摘要、监听归属和 `/readyz`。
8. `formal_verify`：正式进程、摘要、监听、readiness、HTTPS 鉴权复验。
9. `business_verify`：通过正式 HTTPS 创建、重新读取、修改并再次读取独占草稿词表，随后精确清理。
10. `accept`：所有验收及清理完成后，写入 v2 accepted manifest。
11. `unlock`：按 owner 释放锁，保留事务证据。

main 只在 mutation 边界之前跟踪。停服前 main 或基线变化会阻断；一旦开始变更，事务固定候选身份，避免恢复时被后续 main 提交改变目标。

| 状态 | 意义 |
| --- | --- |
| `running` | 前向动作执行中，可能存在未确认的 `pending` 动作 |
| `recovering` | 已进入恢复，不再继续前向安装 |
| `accepted` | 新版本、正式验收和临时数据清理全部通过 |
| `recovered` | 发布失败，旧版本、账本、manifest 和鉴权已复验 |
| `blocked` | 尚未变更正式运行版本，已终止并释放本次锁 |
| `manual_required` | 无法证明归属、清理或恢复安全；保留锁和定位信息 |

释放 active/远端 owner 锁采用原子 rename 到事务归档位置，避免逐文件删除在中断后留下缺 owner 的锁。过早中断导致 owner 不完整时保守阻断，不自动抢锁。

## 中断与迁移恢复

切换使用无 PTY 的 SSH，主机执行忽略挂断信号，因断线丢失的响应可用原事务状态核对。若 operation 锁仍忙，恢复记录 `remote_operation_busy`，等待原操作退出后再对同一 UUID 执行 `resume`。`resume` 校验原计划和工具身份、取得同一 owner 的 operation 锁后观察真实现场，沿用以下判定：

- 尚未变更正式版本：终止事务，清理本次锁。
- 已落盘且身份完整匹配的 accepted/recovered 终态：只完成释放锁。
- 其他已变更现场，包括已完成 `formal_start` 但正式鉴权和业务验收尚未完成：停止本次候选/正式进程、清理本次 fixture，再根据账本和策略恢复旧版本。保留远端完成记录，不重放切换。
- owner 不同、工具改变、账本不一致、恢复失败或未知现场：保留 `manual_required`，禁止猜测性继续。

候选通过环境中的部署 UUID 标记找回，即使创建进程后 PID 尚未落盘也不会按名称批量杀进程。恢复先核精确账本；只有新增版本为审批区间前缀、历史 checksum 不变、迁移都成功时，才可能执行有边界的 down。旧二进制和 manifest 在账本恢复后还原，再做正式 readiness/鉴权复验。

**阶段 B 的合成数据演练不授权测试服真实数据 down，也不证明 PITR 已就绪。** 选择数据库恢复能力时必须提供独立批准的恢复策略。

常规自动 CD 使用固定 `forward_only` 策略与绑定实际基线的隔离升级回执，不要求逐版本审批文件。该回执只证明升级和业务回读，不声明 `synthetic_recovery_verified`，不自动执行数据库 down；已迁移而发布失败时保留事务和失败现场。以下审批文件仅用于手动选择数据库恢复能力的旧策略：

- `verified_down`：演练已通过 bounded down 和旧制品回读；真实环境恢复另有明确批准。控制器仍执行实际账本和数据守卫。
- `manual`：升级链路已验证，但 down 被原子拒绝或明确采用人工恢复。失败后若已迁移，控制器停在 `manual_required`，不自动 down。

策略 JSON 包含 `kind`、`baseline_sha`、`candidate_sha`、`baseline_version`、`candidate_version`、`approval_evidence_sha256`。审批 JSON 存于受保护发布端的 `~/.config/tsz-rust/recovery-approvals/<approval_evidence_sha256>.json`；文件自身 SHA256 必须匹配文件名，正文包含前五个字段及 `baseline_artifact_sha256`、`candidate_artifact_sha256`、`migration_receipt_sha256`、`migration_interval_sha256`。区间摘要按排序 key、无多余空白的 canonical JSON 计算。放置文件属于落实既有审批，不能由生成 plan 自动授予。

## 正式入口验收和数据清理

预检只解析 `.env`，不执行 shell；以内存摘要核对正式进程与文件中的数据库、Redis、鉴权密钥及 Cookie/登录奖励配置，事务期间变更会阻断。每次 systemd 启动前核对固定摘要，要求唯一环境文件为 `/opt/tsz-rust/.env`、WorkingDirectory 为 `/opt/tsz-rust`，拒绝相关配置的冲突 Environment 覆盖；候选和 down 子进程使用同一份已校验环境。要求 `COOKIE_SECURE=true`、基线鉴权所需表字段存在、TLS 正常，且 Python 能生成 bcrypt 随机凭据。`LOGIN_REWARD_ENABLED` 可以为 true 或 false，保持业务配置；它仍参与进程/文件身份及事务漂移校验。登录奖励由独立领取接口结算，当前鉴权和草稿业务烟测不调用该接口；钱包和资金流水等副作用仍由清理守卫阻断。完整业务清理 schema 在候选完成迁移后才检查；鉴权 fixture 使用实际 schema 的外键与已有非外键引用守卫清理，因此旧基线和 down 后不依赖候选新增表。目标 Ubuntu Python 3.10 使用 libcrypt bcrypt；Python 3.13 移除了 `crypt`，无法生成时预检阻断，不安装包或改用固定共享口令。

正式验收前后核对 systemd MainPID、磁盘和 `/proc/<pid>/exe` 摘要，以及 `127.0.0.1:8383` 的唯一监听归属；拒绝残留 smoke 配置、错误 Cookie 配置和进程变更。HTTPS 验收沿用 Secure/HttpOnly/SameSite/Path、refresh 轮换与 logout 规则。

每个 auth/business/recovery fixture 从部署 owner 派生独占 UUID，创建前先证明 ID/email/phone 均不存在。密码和 bcrypt hash 仅在本次进程内存使用；持久化状态只保存归属字段及 hash 指纹，用于中断后核对，不保存口令、Cookie、token 或连接串。固定凭据仅供独立测试 fixture，正式 host 路径始终显式传入随机凭据。

业务验收只创建一份 draft/custom-item 词表，不发布、不购买音频、不发奖励。创建后用新请求读取，修改后再用新请求确认 revision、内容和原备注持久化。

清理先保存精确词表 ID，在用户行锁、词库 advisory 锁及词表行锁下检查归属和外部引用。用户入站外键采用明确依赖白名单，头像上传、教师申请/认证文件等其他引用在删除前拒绝；发现资金、音频、学习或他人引用等超出 fixture 范围的副作用时也拒绝删除。按精确资源删除后，另开只读事务检查实体和引用无残留，并审计该账号精确 Redis 限流键。共享 IP 限流桶属于正常服务状态，不清空 Redis，也不删除共享 IP key。清理失败不会创建 accepted manifest；恢复仍失败时保留锁和状态。

v2 accepted manifest 记录生产 attempt、verification attempt、artifact ID、二进制摘要和验收回执摘要。旧 v1 继续可校验、备份和恢复。

## 隔离验证与真实演练证据

可重复的工具回归：

```bash
python3 -m unittest discover -s ops -p 'test_*.py'
```

事务联测覆盖前向步骤故障、动作后 runner 丢失、锁冲突、来源变化、恢复失败后重试、已完成响应丢失和非法 v2 manifest 输入。联测使用实际文件、原子状态、锁、备份、安装和 manifest，服务、SSH、HTTP 与数据库使用替身。`test_deployment_transaction` 额外注入 200 毫秒往返延迟，分别测量 runner 调用和主机停服窗口，并检查停服后断连、正式已就绪时响应丢失、未知账本的人工恢复判定。

另在 Docker internal network 中使用阶段 B 的真实 Linux 制品、PostgreSQL 18.6、Redis 6.0.20 验证 HTTP 持久化、随机账号登录、精确清理、正常 fixture 不变及外部引用阻断：

- [真实业务与清理证据](evidence/2026-10-25-stage-c-isolated-business.json)
- [随机凭据证据](evidence/2026-10-25-stage-c-random-credentials.json)
- [本轮最终验证与清理回执](evidence/2026-10-25-stage-c-validation.json)

以上阶段 C 本地证据均为 `release_eligible=false`，不替代真实发布。阶段 D 的[正常发布证据](evidence/2026-10-25-stage-d-manual-deployment.json)已覆盖实际 SSH/systemd/nginx、正式鉴权和清理；实际 `apply` 49.436 秒，下载 15.367 秒、上传 11.885 秒，服务器 build=0，正式停服至 ready 的步骤时间上界为 8.091 秒。

无新增迁移时的真实正常发布成功，不证明真实回退、测试服 down/PITR 或人工事故处置成功。后续故障演练须有独立范围和授权，不自动扩展；数据库备份只覆盖快照时刻和数据库，不覆盖外部对象存储。控制器不创建数据库恢复点、不自动验证其新鲜度，也不替代 runbook 的独立现场复查。
