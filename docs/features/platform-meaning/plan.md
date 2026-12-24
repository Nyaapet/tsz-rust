# 全平台词义英文与接口统一

## 范围

「词义」用 `meaning`，复数用 `meanings`。智能词库 Step 3 仍叫「词义与例句」（Meanings and examples）。语义区间用 `meaning group`，释义用 `definition`，例句用 `example`。这次变更覆盖平台对外接口、Web、Admin、共享类型与请求、Rust 和 Agent。Admin 同时调整智能词库 Step 3 的编辑布局，术语改名和界面改动分两个提交。

四仓本地分支均为 `codex/platform-meaning`。基线为 tsz-rust `1efd02ce`、tsz `652422ee`、tsz-admin `5caf6793`、tsz-agent `89b96d0`。本记录随 Rust 仓维护。四仓以各自的 main 为目标，草稿 PR 正文记录对应提交、独立审查、关联 PR 及待核验事项。

## 对外契约

- 新客户端发送 `X-TSZ-Meaning: v1`。Rust [OpenAPI](../../openapi.json) 有 87 个操作声明该头，Agent 有 12 个。Rust 原有 66 个模型涉及 22 种字段名。使用 `meaning_id`、`meaning_ids`、`meaning_group_id`、`meaning_groups`、`dialect_meanings`、`by_meaning` 等。AI 生成的 `meaning` 仍是词义索引，标识和顺序都不变。现有整步容器 `meanings` 继续保留。
- `GET /api/v1/admin/lexicon/entries/{id}/relation-meanings` 兼容旧路径，两个入口共享原有权限检查。共享例句查询参数使用 `meaning_id`。查词反馈分类使用 `missing_meaning`。能力头、结构化错误、发布问题定位也随版本变化。详见[前后端对接](../../frontend-integration.md)。
- 缺省版本保持旧响应。显式传递未知或重复版本、同一数据混用新旧字段时拒绝，禁止覆盖。查询冲突返回 400，版本或 JSON 字段冲突返回 422。鉴权、状态码、可选性、可空性与限额沿用既有规则。缓存按版本区分，协商后的响应包含版本头。
- 只转换平台定义的位置。Rust 从内部 DTO 生成的约束识别结构化字段，Agent 在路由边界按模型转换。前端按新字段直接消费。保留词典原始证据、词头、正文、音视频、历史快照、幂等身份和第三方模型内部协议。无数据库迁移。历史结果根据读取请求呈现，转换版本不能重复执行写操作。
- Admin 读取旧深链接、IndexedDB 草稿、语雀导入进度、撤销记录、工作台文档及未同步消息。存储格式保持原状，避免旧标签页因识别不了新字段而丢失草稿。混合版本的本地备份阻止直接覆盖。

## 实施与验收

1. Agent 在 `src/tsz_agent/api/meaning.py`、`src/tsz_agent/meaning.py` 处理请求和输出，原生导出 `docs/openapi.json` 和 `docs/tsz-input.schema.json`。运行 `uv run python -m tsz_agent.export_openapi --check`，覆盖新请求、旧回放、原文、重复字段与候选引用。
2. Rust 在 [src/api/meaning](../../../src/api/meaning) 处理路由、协商、诊断和委托边界。运行 `SQLX_OFFLINE=true cargo run --locked --all-features --bin export_openapi`，以实际路由测试和独占库验证新旧版本、权限、重复键及混用失败后原稿不变。
3. tsz 的 `packages/types`、`packages/api-client`、`apps/web` 对齐契约，运行 `sync:openapi` 和两端 `sync:consumer-contract`，检验严格运行时模型与发布契约。候选共享包为 `@nyaapet/tsz-frontend-core@0.4.0`。
4. Admin 沿用 `0.3.12` 发布地址及既有 pnpm patch 机制，补丁包含候选共享包 dist 差异。用原生 `buildConsumerContract` 再生成本仓四份补充契约，连同共享包的 Admin 契约一起校验。验证 `pnpm install --frozen-lockfile`、`pnpm test:shared-package`、`pnpm check:admin-ui`、`pnpm typecheck`、`pnpm lint`、`pnpm test` 和 `pnpm build`。

## 可观察结果

| 组合 | 本地证据 |
| --- | --- |
| 旧客户端 + 新 Rust | 旧词条和新写入的草稿均能读取。词头、中文副标题、例句原文不变。 |
| 新客户端 + 旧 Rust | 严格读取失败。旧服务拒绝新版草稿，单次写入返回 422，重新读取版本和内容不变。禁止按旧格式重发。 |
| 新客户端 + 新 Rust | 新版 Admin 在 Step 3 保存 apple 后刷新，旧服务、候选服务旧格式和新版格式均返回 HTTP 200、revision 5，副标题原文一致。切换英文后显示 Meaning index、Meaning 1、Meaning groups。 |
| Web + Rust | 浏览器查词 sense 显示「感觉」与「意义」及原句。通过 HTTP 补验词表、听写、学习任务和反馈；重复提交没有生成额外批次或回执。 |
| Rust + Agent | 真实服务经本地模拟模型生成 bank 的词义和 sense 的释义，再读候选，保留人工审核标记。未调用付费模型。退役的来源回调只测模拟协议。 |

以上均为独占本地环境。初次联调时 Rust 契约 SHA-256 为 `50ab8d9f99fd17d4b4c6f18ae905bca00ecbe13a540da60503331402e3d5203c`，Agent 为 `66edee957d7bafea39c73c0ed334b558f66889e4c16b443ee1028bbef673c6a6`。未执行线上验证。

## 验证记录

- Admin 在最终共享包候选上通过 290 份测试文件的 4586 项测试、6 个包的类型检查与 lint、生产构建、共享包一致性、界面规范和 5 份消费契约校验。初次联调所用候选包 SHA-256 为 `362032e7a0d79d51240887b92867549d57bc4d9f4f0387ce7ced7d57422483b7`。临时补丁与候选 dist 只差编译后 JavaScript 的行末空格，未手工修改生成字段。
- tsz 全仓 3286 项测试通过。补齐操作级请求头后重跑 1027 项 API 测试、受影响类型检查和 lint、Web 生产构建、端到端 API 校验。最后一次契约声明完善只改变快照、契约和来源元数据，复用之前的页面交互证据。
- Rust 通过格式检查、Clippy、71 项定向单测和 45 项集成测试。Agent 通过 821 项测试、迁移一致性、Ruff、mypy、构建与原生契约导出检查。未跑完整 Rust 测试集。新旧共享客户端连接新服务各通过 13 项真实请求。新版连接旧服务的 8 项读取被拒，3 项学习读取仍可用。
- 隔离数据库、Redis、临时账号、样本、凭据、模拟服务和测试站点存储已清理。未创建 OSS 测试对象。

## Admin 词义与例句

- Step 3 复用词形页的词性切换。目录以词义 ID 保持当前编辑位置，序号和把手共用拖动区域，只改变当前词性下的顺序。搜索显示原序号，筛选期间禁止拖动。撤销和重做只应用位置变化，不能覆盖后续正文编辑。
- 右侧保留释义、例句、常见译词、拓展词与更多属性，语义区间和语法结构在抽屉内编辑。移除已有例句只解除引用。已填写的释义、例句和译文先确认，未编辑的空行可直接移除。
- 例句和英文释义沿用词形配音工具，保留停顿、关联、标注、编辑历史与取消行为。帮助框在靠近窗口右侧时向内展开。
- 界面迭代期间 Admin 全仓 4604 项测试通过，最终目录与说明框改动后定向 366 项通过，类型、lint、样式和生产构建通过。内置浏览器使用独立样本验证两档桌面宽度、深浅色、排序、取消和保存回读。真实接口验证见上文，最终 UI 未重新接入真实服务，没有调用付费语音或模型。

## 推送前独立复核

- Admin 修复语雀导入进度中的建议来源、区间冲突选项和当前行，以及旧版查词反馈筛选。语义区间详情的未应用编辑纳入离开与刷新保护，连续拖动不同词义不再受旧把手失焦影响。605 项定向回归通过，内置浏览器以隔离样本复验连续拖动及取消。
- Rust 对受协议影响的字段保留数组层级，拒绝以位置数组表示对象或以对象表示字符串枚举，避免跳过版本校验。增量回归通过 19 项单测和 4 项隔离集成测试，覆盖错误请求返回 422 且草稿版本不变。Web 和 Admin 的错误优先级见[对接说明](../../frontend-integration.md)。
- 能力目录 GET、草稿 GET 和 PUT 的 OpenAPI 补充语义区间、词义元数据两种可选能力头，现有客户端已显式传递。最终候选 Rust 契约 SHA-256 为 `5f40b469fc8c64f59bf0652959f085acda26f91b294cbde1839043226ed2a56e`。Web 重新生成两份快照和消费契约，1027 项 API 测试通过。Admin 补丁、锁文件已按新候选包更新，冻结安装通过。共享包候选文件 SHA-256 为 `d0ef518ac80e07d17e9abef47e3d1552c8840939dc756d4ce7eafa3f49b69b63`，该文件仅在本地打包，正式发包需重新从审核后的源代码构建。
- 草稿 PR 的固定预检目标使用本组 Rust 候选，具体提交、审查轮次和跨仓链接记录在各 PR 正文。预检只验证候选组合，不能作为线上版本证明。

## 发布依赖与回退

本轮交付止于四仓草稿 PR，不合并、发包或部署。当前线上制品与部署状态未核验。旧预检目标 `8acc20c8` 与新契约不兼容。获得对应授权后，依次升级 Agent、Rust，按实际 Rust 主线提交更新 Web 与 Admin 的 `deploy/api-target.json` 并重跑预检，发布共享包，升级 Admin 所有清单及锁文件、移除临时补丁，再发布两端。回退时先退客户端，再退 Rust 和 Agent。旧服务曾缓存的响应可能缺少新 Vary，切换时需验证旧缓存失效。现有代理同源，若另设跨域网关须放行协商头。
