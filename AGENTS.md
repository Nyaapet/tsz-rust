# AGENTS.md

`tsz-rust` 维护天生会背的 Rust API、PostgreSQL 迁移、OpenAPI 和后端发布。Web 与共享前端包由 `tsz` 维护，平台后台由 `tsz-admin` 维护，委托服务由 `tsz-agent` 维护。 [项目结构](docs/project-structure.md) · [文档导航](docs/README.md)

## 工作区与任务记录

- 新任务先 `git fetch origin`，从最新 `origin/main` 创建独立任务分支和 worktree，默认 `codex/<slug>`。复用本任务已有的 worktree 和 PR。保留用户改动，确保同一 checkout/index 只有一个写入者。经 PR 进入 main，禁止在 main 或 dev 上直接开发、提交或推送。
- 跨仓只维护一份主记录。小改动用任务描述，一般单模块改动在对话或已有记录中写清方案与验收。复杂跨仓、契约、权限或迁移改动在 `docs/features/<slug>/` 记录必要的设计、验收和剩余依赖，各仓 PR 引用同一记录。
- 多步骤任务先核对已有实现、可复用能力和阻塞，再确定剩余步骤与验证。仅较长任务需要估时，超出估计 50% 时说明原因和后续路径。需求、方案及授权明确后连续推进，仅在产品行为、范围、不可逆风险或授权需要决定时提问。

## 按任务选择入口

项目流程维护在 `.agents/skills/`，`.claude/skills/` 提供兼容入口及宿主适配。按阶段主动调用 Superpowers，复用已有设计、实施与验证。Superpowers 不可用时沿用项目流程并在交付时说明。子代理须有宿主支持及相应授权。

### 任务控制与检查点

- 工程任务先使用 `task-control` 输出任务卡和执行计划，按检查点汇报。发现范围、契约、迁移策略、不可逆风险或交付终点变化时暂停确认。
- 调查、设计、实现、验证、PR、CI 和部署按阶段推进。小改动保持最小范围，不因加载测试或契约技能自动扩展为全量流程。
- 跨仓真实链路优先使用选定前端仓的项目级 `test` 技能和 Codex 内置浏览器。浏览器无法使用时，记录已完成的代码或 HTTP 验证，不自动切换其他浏览器。

- **小改动** 直接做最小修改并定向验证。纯文档或规则改动检查格式、链接和事实一致性。
- **Bug 或测试失败** 固定版本和现场，用 `systematic-debugging` 复现并定位，再做最小修复与原路径回归。 [Bug 修复](.agents/skills/bugfix/SKILL.md)
- **新功能或跨仓改动** 核对能力、契约与依赖。新功能或新方案用 `brainstorming`，需要多步骤实现计划时用 `writing-plans`。仅评估时交付方案。 [功能开发](.agents/skills/feature/SKILL.md)
- **回归测试** 对业务逻辑和可稳定复现的 Bug 优先测试先行。补回归时用 `test-driven-development` 先确认旧行为失败，再验证修复。 [测试技能](.agents/skills/test/SKILL.md) · [测试指南](docs/testing-guide.md)
- **环境、契约与词条发布** 排查进程或依赖连接读本地环境技能，API 变更读契约技能，词条入库按词条发布技能及已有授权执行。 [本地环境](.agents/skills/dev-env/SKILL.md) · [契约同步](.agents/skills/contract-sync/SKILL.md) · [词条发布](.agents/skills/publish-word/SKILL.md)

## API、数据库与验证

- **API** 沿 handler、DTO、服务和数据约束核对权限、状态码、Problem Details、字段可选性与枚举。变更接口时原生导出 OpenAPI，并同步实际受影响的 wire 类型、运行时 schema 和调用点。Admin 验证锁定版本的共享包契约，与 Web 分开验收。 [OpenAPI](docs/openapi.json) · [前后端对接](docs/frontend-integration.md)
- **数据库** 启动服务会执行迁移。先确认数据库归属、schema 及 Redis 隔离，再启动或刷新 SQLx 缓存。迁移 up/down 成对，在隔离库验证两向和已有数据，明确数据损失及回退限制。SQL 或 schema 变动时同步受影响的 `.sqlx`。禁止用启动试探未知数据库，禁止清空共享数据库或 Redis。 [迁移目录](migrations/) · [环境核对](.agents/skills/dev-env/references/environment-checks.md)
- **本地与 CI** 迭代按风险跑受影响检查，新增集成测试目标纳入 CI 分区。同版本、配置、依赖和环境的证据可复用，原生 hooks 和 CI 照常执行。main 只有核实同仓 PR 成功 CI、相同测试文件树与本次合并来源后才可复用测试，手动 CI 重跑。 [工具链](rust-toolchain.toml) · [Git hooks](.githooks/) · [CI](.github/workflows/ci.yml) · [CI 测试复用](ops/ci_pr_test_proof.py)
- **语音验证** 覆盖权限、计费与退款、幂等、事务与并发、资产归属与引用、迁移及失败恢复。交付门以业务断言为准，省去重复路径、音频效果、逐音色样本和真实 Azure/OSS 生成试听。
- **真实联调** 按实际消费者 checkout 的 `.agents/skills/test/references/real-backend-acceptance.md` 核对版本、代理、mock 与数据隔离。页面用 Codex 内置浏览器验证，持久化需重新请求或重新打开确认。记录缺环境或凭据造成的未验证项，单测和 mock 成功不能替代联调。

## 提交、发布与验收

- 实施者在报告完成前用 `verification-before-completion` 核对验收。获准推送时，对待推送精确提交做一次独立审查。修复后定向验证及增量复查，范围扩大或初审假设失效时全量重审。 [提交、推送与 PR](.agents/skills/ship/SKILL.md)
- 「开 PR」或「ship」包含所需的提交、推送与 PR。仅实施到验证为止。合并、部署和数据恢复按对应授权执行，沿用已有同范围授权。
- 配套发布先验证新旧版本组合、迁移和回退限制，再确定顺序。后端用精确 `origin/main` 成功 CI 制品及候选携带的 `ops/deploy_test.py plan/apply/status/resume`。手动部署按技能区分宿主，Codex 使用项目 `backend_deploy_runner`，Claude 直接执行同一流程。 [配套发布清单](.agents/skills/contract-sync/references/paired-release.md) · [部署技能](.agents/skills/deploy/SKILL.md)
- `tshb-test` 的常规自动部署复用同一控制器。部署输入一致时，核验在线状态后跳过。自动迁移仅允许 `forward_only`，数据库 down、PITR 或恢复业务数据需按操作手册核实授权。服务器只消费校验后的 CI 制品，禁止现场重建、拉取源码或绕过控制器。生产启用 HTTPS 和 Secure cookie。 [运行与部署](docs/deployment.md)
- 分别报告代码验证、真实联调、PR/CI 与各组件部署验收，只执行本次约定阶段。失败、未运行和未知分别说明。

## tshb-test 临时测试数据

1. **创建前** 固定唯一批次、隔离 fixture、精确 ID、依赖与清理办法。避开正常业务数据、共享账号和资源。需要修改既有状态时记录原值并恢复。会创建 OSS 对象的批次使用 `tshb-test-assets/temporary-tests/<run-id>/`。接口须支持该前缀。在选定前端 checkout 运行 `scripts/cleanup-test-oss.py --run-id <run-id> --check-permissions`，验证列举、指定版本读取和永久删除权限后再创建。 [测试资源配置](ops/test-resources/README.md)
2. **完成、失败或中断后** 停止本批写入，核对归属、外部引用及并发影响后自动清理。按精确 ID 和依赖顺序执行批次清理。使用项目脚本时，`--apply` 只处理本次专用 OSS 前缀，永久删除全部对象版本和删除标记并复查。随后清理本次数据库实体及专属登记、会话和缓存。归档、禁用或生命周期回收不能代替删除。 [词库批次清理](docs/test-resource-purge.md)
3. **复查** 确认本次实体及引用、版本化对象和缓存无残留，核实正常数据仍在。清除临时凭据、原始样本、完整测试数据副本及专用浏览器数据，保留脱敏回执。恢复中断任务先核对已创建和已清理的资源。发现归属不明、正常业务引用或清理失败时，停止有风险的删除，继续安全清理并报告具体残留。只有扩大范围或影响正常数据时再确认。
