# 前后端对接指南

本文说明本仓的接口、消费者与兼容边界。各功能的日期和验收说明对应当时的版本。使用某个环境时，核实实际部署的组件、配置、权限和验收结果。

## 契约来源与消费者

请求、响应、枚举、字段可空性及状态码以所选后端提交的 OpenAPI 和实现为准。稳定错误码使用 RFC 9457 响应。字段保持 `snake_case`。 [OpenAPI](openapi.json) · [API 错误](api-errors.md) · [词库模型](word-data-model.md) · [用户域](user-domain-reference.md)

- **Web** 由 `tsz` 的 `apps/web` 消费本仓 API。该仓维护共享的 wire 类型、API 客户端、运行时 schema 与按消费者生成的发布契约。 [Web 与共享包的契约同步](https://github.com/LonelyFellas/tsz/blob/main/.agents/skills/contract-sync/SKILL.md)
- **Admin** 在 `tsz-admin` 独立开发、验证和发布。其业务调用复用锁定版本的 `@nyaapet/tsz-frontend-core`，发布检查读取该版本随包发行的 Admin 契约。影响共享请求或后台契约时，在 `tsz` 更新对应生成物，并在 Admin 验证候选共享包、锁文件及实际调用。 [Admin 项目入口](https://github.com/Nyaapet/tsz-admin/blob/main/README.md)
- **Agent** 由 `tsz-agent` 维护独立的服务契约。涉及委托、回调、模型账本或 worker 的改动按任务 checkout 的 `docs/integration.md` 核对服务端与实际消费者版本。

## 本地联调与同步

Rust API 前缀为 `/api/v1`，`PORT` 默认 `8383`。Web 与 Admin 的本地代理默认连接 `http://localhost:8383/api/v1`，可用 `BACKEND_API_URL` 指向本次后端。联调前确认 checkout、运行进程和配置对应同一组候选。

导出和同步时，以配套 Rust checkout 的 `docs/openapi.json` 为输入。在维护共享包的 `tsz` checkout 执行快照生成和受影响消费者的发布契约生成，审查差异后验证实际调用。 [Rust 导出与兼容验证](../.agents/skills/contract-sync/SKILL.md) · [前端生成命令](https://github.com/LonelyFellas/tsz/blob/main/.agents/skills/contract-sync/SKILL.md)

## 词义接口版本

[OpenAPI](openapi.json) 展示携带 `X-TSZ-Meaning: v1` 的请求与响应。Web、Admin 和 Rust 调用 Agent 时按版本约定使用 `meaning`、`meanings`、`meaning_id` 与组合字段。无协商头时沿用旧客户端版本。不要混用字段、新旧能力头或重复传递版本。查询参数版本冲突返回 400，正文或版本头冲突返回 422，Admin 路由先执行外层权限检查。Web 路由先校验版本头，再提取路由所需的用户身份。例如未登录访问查词接口，未知版本返回 422，有效版本返回 401。

- 智能词库草稿的 `meanings` 是词义列表，`meaning_groups` 是语义区间列表。原本就有的词义步骤容器 `meanings` 保留。能力头包括 `x-tsz-next-meaning-metadata`、`x-tsz-next-meaning-groups`、`x-tsz-next-meaning-group-subtitles`，值均为 `v1`。
- 获取拓展词候选的发布词义使用 `GET /api/v1/admin/lexicon/entries/{id}/relation-meanings`。旧路径作为别名，权限一致。共享例句查询使用 `meaning_id`，查词反馈与后台反馈筛选使用 `missing_meaning`。
- 保留草稿、已发布快照、引用身份和幂等键。重复读取按本次协商版本呈现，用户填写的原文、词典证据和工作台文档正文不参与替换。先升级 Agent，再升级 Rust，最后升级共享包和前端。回退顺序相反。不要通过切换协议重试写操作。详见[配套方案](features/platform-meaning/plan.md)。

## AI 模型探测与选择

超级管理员通过 `GET /api/v1/admin/ai-models/probes` 读取 Agent 的探测报告，通过同路径 `POST` 启动探测并获取首份报告（202）。用 `GET /api/v1/admin/ai-models/model` 读取当前出题模型，`PUT` 提交 `source`、`provider_id` 与 `model_id`，保存后返回当前选择。来源仅限 `direct` 和 `chatgpt`。每次请求都核对当前超级管理员身份，成功响应带 `Cache-Control: no-store`。

Rust 通过 Agent 的 `/v1/model-probes` 和 `/v1/model-selection` 访问模型。直连模型的凭据由 Agent 管理。ChatGPT 账号仍由独立的 `/api/v1/admin/chatgpt` 系列接口管理。模型来源限制只适用于选择和探测，历史账单保留原模型名称。配套升级时先让 Agent 的选择和探测报告符合新来源约束，再协调切换 Rust 与后台的管理路径。

## 智能词库 AI 工作台

主记录见 `tsz-admin/docs/features/lexicon-ai-studio/plan.md`。工作台接口均需 `words.access` 和 `words.edit`。在 `/api/v1/admin/lexicon-next/studio` 读取和保存当前管理员的私有文档。首次 GET 返回版本 0 和空串。PUT 传当前版本及最多 32 MiB 的 UTF-8 JSON 原文，成功后版本加一。遇到 409 应保留本地编辑并重新读取，旧 API 的 404 不代表空文档或保存成功。

语雀导入见 `tsz-admin/docs/features/lexicon-ai-studio/yuque-import.md`。`POST /api/v1/admin/lexicon-next/studio/yuque` 只收 `{ url }`，无需开启模型能力。仅支持 `https://www.yuque.com/账号/知识库/文档`，三段标识只允许 ASCII 字母、数字、连字符和下划线，完整链接最多 2048 字符。服务端丢弃查询参数和锚点，匿名读取已发布的公开文档，不跟随跳转。返回 `{ title, body_html }`，客户端须惰性解析正文，不可直接渲染或加载嵌入资源。

每个账号每分钟最多读取 12 次，每个服务进程最多同时读取 4 篇，单次下载限 25 秒、16 MiB。HTTP 422 的 `meta.code` 区分链接错误 `yuque_invalid_url`、无法公开访问 `yuque_not_public`、文档失效 `yuque_not_found` 和格式不支持 `yuque_format`。超大返回 413，限流或并发占满返回 429，上游超时或不可用返回 503。读取失败时保留输入，允许重试，不调用模型猜测内容。

`POST /api/v1/admin/lexicon-next/studio/chat` 仅传本轮对话所需内容。可选的 `images` 数组按顺序携带本轮原图，每项提供 `name` 和 `data_url`。无图时省略或传空数组，不能传 `null`。仅接受 PNG、JPEG 和 WebP 的标准 Base64 数据地址，JPEG 使用 `image/jpeg`。Rust 校验文件签名，不访问外部图片地址，不把原图写入工作台文档。每次最多 8 张，解码后单张最多 10 MiB、合计最多 16 MiB。整个对话请求上限为 40 MiB，扣除图片数据地址后仍限 16 MiB。

工作台的 `chat` 和 `estimate` 共用可选字段 `model`（默认 `deepseek-flash`，可选 `deepseek-v4-pro`）与 `reasoning_effort`（默认 `none`，可选 `low`、`high`、`max`）。两者均不接受 `null`。V4 Pro 仅支持文字，请求带图时返回 422，不丢弃图片或自动更换模型。旧调用省略这两个字段，保持 Flash 关闭推理。先升级 Agent，再升级 Rust 和后台，旧服务会拒绝新增字段。

`POST /api/v1/admin/lexicon-next/studio/estimate` 按聊天输入预估窗口用量与压缩范围，不调用付费模型。`POST /api/v1/admin/lexicon-next/studio/receipt` 只接收本次 `request_id`，按登录管理员查回执。客户端使用 `output_tokens × 1000 / duration_ms` 计算平均速度，未知或零耗时时不推断速度。首字等待由浏览器独立测量。

对话请求可另传 `requirements`、`continuation`、`graded` 和 `context_report`，均不可传 `null`。`history` 最多 8192 条，每条 1 至 64000 字符。按时间排列的用户要求独立于对话历史，最多 4096 条，每条 1 至 4000 字符，合计最多 1048576 字符。续写要原样传入已显示的前缀。对话、模板生成和试生成的前缀与每次新增文本分别最多 32000 字符。保存模板或作为 `instructions` 使用时仍限 4000 字符。只有 `mode=preview` 可以设 `graded=true` 请求六级结构化试生成。

Agent 按 1048576 token 的上下文窗口估算输入，在达到 90% 时自动压缩，并预留 8192 token 供回复使用。仅在显式传入 `context_report=true` 时，逐行 JSON 的首行可出现一次 `type=context`，包含压缩前的估算量 `input_tokens`、实际发送内容的估算量 `sent_tokens` 和是否已压缩 `compressed`。两项估算均为非负整数，发送量不能超过原估算量或 1040384，未压缩时两者须相等。该行不计入回答正文。

工作台对话从请求到流结束共用 165 秒。响应为逐行 JSON，只有以唯一 `done` 结束的非空答复可以采纳。中断或出错后不要自动重发。流内的 `output_limit` 表示模型输出达到上限，`answer_too_long` 表示答复超过字符限制，`generation_timeout` 表示生成超时，`context_limit` 表示上下文超限。派发前发现上下文超限时返回 HTTP 422，`code=invalid_request_body` 且 `meta.code=context_limit`。

板块生成、候选查询及追问可在 `NextAgentInput` 提供 `studio_instructions`，候选按编辑者、草稿快照和规则隔离，旧请求省略此字段。

先更新 Agent，再更新 Rust、共享包与 Admin。迁移 `20261215005900` 新增工作台表，已保存文档时拒绝降级。后续迁移 `20261215010000` 将文档上限从 2 MiB 提升到 32 MiB，有超过 2 MiB 的文档时拒绝回退至旧上限。回退服务须保留对已应用迁移的支持。

## 新版词库语言筛选

`lexicon-next` 的 `/entries`、`/workspace/entries`、`/workspace/stats` 和 `/workspace/creators` 接受可选 `target_language` / `medium_locale`。选定媒介语言后，词条须具备对应释义或译词，词义搜索与常见释义仅取该语言；省略时保留空草稿。管理列表、垃圾桶、计数和统计复用过滤条件，旧请求与响应结构保持兼容。配套后端须先于启用筛选参数的前端发布；主任务与验收记录在前端仓库 `docs/features/lexicon-language-filters/README.md`。

## 新版词库词条状态

`GET /api/v1/admin/lexicon-next/workspace/entry-states?entry_ids=<uuid>,<uuid>` 需要 `words.access`。每次可查 1 至 50 个不同的非零 UUID，按输入顺序返回 `items`，不存在的词条省略。每项包含 `entry_id`、`status`、`revision`、`lifecycle_revision`、`medium_locale`、`has_unpublished_changes` 和 `current`。无发布历史时 `current` 为 null，否则只含发布 ID 和当时的草稿修订。单独修改共享例句也会影响待发布标记。归档后的历史快照仍由原 `/entries/{id}/publication` 读取。

单词条查询可带 `include_sentences=true`，另需 `sentences.access`，返回当前引用例句去重后的 `sentence_revisions: [{id,revision}]`。未请求时省略该字段。参数无效返回 400，未登录返回 401，权限不足返回 403。新版 Admin 只在路由不存在时回退到原有读取，不可用 403 触发回退。详见[第五阶段记录](features/lexicon-next-architecture-assessment/2026-12-13.md#第五阶段实施与验收)。

## 新版词库引用检查

`GET /api/v1/admin/lexicon-next/entries/{id}/inbound-references` 读取当前草稿和生效发布版中的入站关联。分页总数只包含调用者可查看的引用。访问需要 `words.access`，例句明细另需 `sentences.access`。先发布 API，再发布 Admin。契约口径与验收记录见前端仓库 `docs/features/lexicon-next-inbound-references/README.md`。

## 推荐音色多选（禅道 #193）

客户端携带 `X-TSZ-Voice-Versions: v5` 读取和保存多选推荐来源；`voice_ids`、`contribution_ids` 与音色池同为最多 2000 项，仍校验去重和贡献版本归属。`recommendation_order` 记录已选推荐项 ID，来源对象保留首组身份及全部局部贡献。旧 v4 及以下读取隐藏超出旧上限的来源对象，保留音色配置；旧客户端不能覆盖已有多选来源，须刷新后保存。

无数据库迁移，先发布后端，再发布配套前端。新前端的 v5 请求不能先接旧 API；已有多选数据写入后，回退前端只能使用兼容视图，不能编辑该配置，后端回退也须保留多选协议支持。任务与验证主记录由前端任务 #193 的 PR 维护，后端 PR 引用同一记录。

## 独立创建例句

禅道 #154 的契约、兼容顺序及真实联调记录统一维护在前端仓库 `docs/features/independent-sentence-creation/README.md`。

## 智能词库列表筛选

搜索栏重排与创建人独立筛选的主记录在前端 `docs/features/dictionary-search-layout/README.md`。列表新增可选 `headword`（仅词面）和 `created_by`（管理员 UUID），与其他条件取交集；旧 `q` 保留词面或创建人混合匹配。`GET /admin/lexicon/entries/creators` 仅返回有词条的创建人 ID 与姓名，要求 `words.access`，包含已停用的历史创建人。发布须先后端再前端，无数据库迁移；回退后端前先回退配套前端。

## 身份与错误处理

- Web 用户与管理端是不同身份域，分别使用 `/auth/*` 与 `/admin/auth/*`；不能混用 access token、refresh cookie 或登录状态。
- Web 业务接口要求账号已绑定手机号，否则返回 `403 phone_binding_required`。无手机号账号仍可登录/注册、恢复和读取会话、绑定联系方式、修改密码、退出或注销；前端应在业务与新用户引导前补绑。
- 手机号只能换绑，发码和最终解绑都会拒绝解绑手机号（`403 phone_unbind_forbidden`）；邮箱解绑仍受至少保留一种联系方式约束。绑定/换绑继续返回 204、撤销全部会话，随后可通过 `/auth/login-otp` 使用手机号验证码登录。
- 配套需求与设计集中在前端仓库 `docs/features/require-phone-binding/`。发布顺序为先前端补绑入口，再后端业务限制；真实短信发送仍需接入供应商。
- `GET /api/v1/me` 返回用户档案包壳与真实学习配置；`GET /api/v1/auth/me` 保留扁平 `UserProfile`，兼容既有消费者。
- 本人昵称保存为 `PATCH /api/v1/me`，仅接收 `display_name`，返回 `{ user: UserProfile }`。昵称按 Rust trim 后的 Unicode 码点计数（1–50），拒绝剩余 Cc/Cf 和 `< >`，不变更安全版本或会话。前端按 `invalid_display_name` 识别校验错误，并对齐 BOM/U+0085 的空白边界。
- 昵称写入后资料装配或网络响应仍可能失败；相同昵称可安全重试，以重新读取确认当前值。无需数据库迁移；推荐先发布 additive 后端，再发布配套前端。后端回退后新保存接口恢复 404，但已写昵称仍可读取，前端必须提示未保存。
- access token 通过 Bearer header 发送；刷新会话使用 HttpOnly cookie。cookie 的路径、刷新轮换和安全边界见[Token 设计](auth-token-design.md)、[会话刷新设计](session-refresh-design.md)，实际实现以两个身份域的 handler 为准。
- 前端鉴权逻辑集中在 `@tsz/shared/auth`。授权失败与会话过期应按 HTTP 状态及稳定 `code` 区分，不匹配 `detail` 文案，不对所有 403 一律刷新。
- 生产环境必须使用 HTTPS 与 Secure cookie。临时 HTTP 测试不能成为生产关闭 `COOKIE_SECURE` 的理由。

## 个人学习配置

`GET /api/v1/me` 返回 `{ user, active_role, learning_settings, onboarded }`。学生尚未明确选择时配置为 `null`、`onboarded=false`，包括没有学生资料行的已有账号；不回填默认级别。仅有教师身份的账号不要求个人学习引导。

`PUT /api/v1/me/learning-settings` 成对提交 `cefr_level`（A1–C2）和 `english_variant`（BrE/AmE）。首次保存创建或更新学生资料并固定难度；后续只允许相同难度下切换英美偏好。同载荷可重试，修改难度返回 `409 cefr_level_locked` 且两项均不变；没有学生身份返回 403。

新客户端首次确认使用 `POST /api/v1/me/learning-settings`，两项均与现有设置相同时重试成功，等级不同时返回 `409 cefr_level_locked`，仅口音不同时返回 `409 learning_settings_already_initialized`。日常修改使用 `PATCH /api/v1/me/learning-settings`，只接受 `english_variant`，尚未首次确认时返回 `409 learning_settings_required`。三个写接口均返回 `{ learning_settings, onboarded }`，要求学生身份及已绑定手机。旧 PUT 仅供兼容，无法区分旧首次请求重放和用户主动修改口音。

当前服务装配的模拟验证码通道使用 `000000`，仍需先申请并遵循用途、过期、次数和单次消费限制。真实通道使用六位随机码，接入和开放前须验证真实投递。

前端用真实读取结果驱动登录、会话恢复与引导。已完成账号不能通过引导页、测评结果或查询参数重新定级；个人资料页只读难度、可修改英美偏好。无数据库迁移，先发布后端再切换前端读取 `/me`；旧 `/auth/me` 保留兼容，新前端不能先部署到没有 GET `/me` 的旧后端。配置持久化不代表尚未提供的学习内容下发接口已经接入。

## 词表阅读（WL-03）

公开及本人词表的 `/{id}/items` 保持默认标准响应，显式 `view=full` 才返回词形、词形对应词义、地区拼写、字典音标及配置展示名。`sort=author|label_asc|label_desc` 在分页前排序，仅改变阅读顺序，不写作者编排。新响应仅来自当前可用 V3 发布内容；公开响应不包含作者私密备注。

旧 Web/Admin 的严格 runtime 可继续接受候选后端的默认标准/审核响应；不能向旧消费者无条件发送完整字段。发布顺序为后端 → Web，Admin 默认读取不变。新 Web 连接旧 API 时标准默认请求仍可读，完整/新增排序参数会被拒绝，页面明确提示失败并允许切回默认；不能前端先开放这些能力。本批无迁移，回退 Web 不改变数据，仍须保留已发布的 coins/注销 schema 与安全边界。需求和验收集中在前端 `docs/features/coins-system/wordlist-foundation-design.md` 与 `wordlists-tips-acceptance.md`。

## 词表投币

`POST /wordlists/{id}/tips` 的新事件 `amount` 只允许字符串 `"1"`、`"2"`，每人每词表累计最多 2 枚（可 1+1），超额返回 `409 word_list_tip_limit`。可选 `like` 默认 false，true 时与投币同事务置赞；已赞不重复通知，失败整体回滚。原响应 shape、全额作者收入及历史事实不变，无经验奖励。历史成功请求仍能原金额重放，省略/false 不改变旧请求 hash，true 参与 hash；回放不恢复后来取消的赞。

新增鉴权 `GET /me/wordlist-tip-states?ids=<1–100 个逗号分隔 UUID>`，响应 `{items:[{wordlist_id,tip_amount:string}]}`，ID 去重并返回本人累计，无记录为 `"0"`，历史累计可大于 2；`Cache-Control: private, no-store`。无迁移，先发布后端再接入前端；旧前端新发 3 枚及以上会被拒绝，新前端连接旧后端时不得把新状态端点的 404 当作零累计。

## 单词表学习进度

`GET /api/v1/me/wordlists/{id}/learning-progress` 返回当前学生在本人或公开词表中的整表统计。按 `revision` 对齐内容，用 `item_id` 关联词条。`units` 是当前可练词义，按题型返回 `answered`、`graded` 和 `correct`。独立跟读归入可选的 `read_aloud`。覆盖按词和词义去重，正确率用总答对数除以总判定数。接口仅新增，旧后端 404 时保留阅读。主记录见前端 `docs/features/wordlist-learning/README.md`。

## 学生学习任务（LT-01～LT-04）

`/me/learning-tasks` 与 `/me/learning-runs` 提供学生自建每日/长期任务、出题预览、固定轮次、首次有效作答和历史。题型为中文释义拼写英文，必须具备学生资格、已绑定手机号和真实学习设置。题目与判定由服务端固定；全部有效作答即完成，正确率独立统计，不发放 coins。

每日北京时间 04:00 换日，整个任务 ends_at 可缩短当前轮次；长期轮次完成后通过 after_run_id 明确再开。创建、开始及首答请求须保留幂等键，未知结果不能换键重答。普通发布/词表重命名或追加不改本轮答案；来源撤回、固定成员移除或归档代际变化使未完成轮失效，历史内容按当前权限裁剪。

发布顺序为后端 → Web，Admin 无功能变更。已有接口响应保持不变；旧 API 对学习路由返回 404，新 Web 明确提示尚未就绪。迁移 `20261007010000` 新增六张学习表，有学习事实时 down 拒绝执行；旧二进制的严格 SQLx 校验也会拒绝新 schema。回退时保留数据和当前后端，或另制兼容回退构建，不能直接删表换旧二进制。配套需求与隔离验收证据集中在前端 `docs/features/coins-system/learning-task-foundation-design.md` 第 10 节。

### 单选题答后解析

跨仓主记录见 `tsz` 的 `docs/features/algorithmic-choice/single-choice-ui.md`。`GET /me/learning-capabilities` 的 `practice_features` 含 `choice_explanation_v1` 时，已答单选题展开解析才调用 `GET /me/learning-runs/{id}/questions/{question_id}/choice-explanation`。按当前题的 `option_id` 对齐 `options` 中的 `spelling` 和 `definition`。可选的 `example` 提供 `text`、`translation`，`highlight_start` 和 `highlight_end` 是英文原文的 Unicode 码点左闭右开区间。未答返回 403，其他用户、来源不可用或非单选题返回 404。旧服务按 `feedback.explanation` 原文展示。提交、回执和题目列表契约不变。

### 看英文选释义

在 `X-TSZ-Learning-Capabilities` 中追加 `choice-en-to-zh-v1`（保留原有单选和拼写回退能力）。仅当 `/me/learning-capabilities` 公布 `choice_en_to_zh` 时，才将该题型用于新建单选任务。旧任务、答题记录和中选英快照保留原题型；不支持新能力的客户端不会列出新任务，不能打开新题型轮次。

按每道题实际返回的 `meaning_choice` 渲染英文词面和中文选项，提交所选 `option_id`；混合任务中没有该字段时按原题面处理。未答的可用英选中题可请求现有题目音频接口，`audio: null` 时仍能正常作答；旧题不提前播放答案。迁移 `20261205130000` 不改写历史记录，有新题型事实时禁止回退迁移。配套前端必须先核对 capability，再启用新题型。

支持词形拼写和结构释义多选的客户端在上述能力之外声明 `multi-select-v1`、`practice-config-v1`、`strict-choice-v1` 和 `wordlist-spelling-v1`，从能力响应读取 `form_spelling_zh_to_en`、`multi_select_en_to_zh` 后再创建相应计划。多选计划显式保存 `choice_policy`，仅多选使用 `strict_tiered_v1`，同时允许拼写用 `mixed_tiered_v1`，同时允许英选中单选用 `multi_single_v1`，三种都允许用 `multi_single_spelling_v1`。实际题型由题目快照决定。

多选题按 `multi_select.text`、字符区间和选项展示。提交 `question_id`、`idempotency_key`、`selected_option_ids`，数组顺序与评分无关。重复 ID、空集合以及其他题的 ID 均无效。答后读取 `feedback.selected_option_ids` 和 `feedback.correct_option_ids`。旧拼写和单选继续通过 `answer` 提交。新题型依赖迁移 `20261206150000` 和 `20261206150500`。已有新题型作答、任务或提示记录时，两组迁移均拒绝回退。词表直练的原形拼写预览传 `reuse_active: true`，优先续上同词表、同学习设置下仍可作答的旧拼写轮次。

需要在同一计划练习跟读时，客户端还需声明 `mixed-follow-along-v1`，并在服务端公布对应能力后提交 `follow_along_mode: "mixed_v1"`。原形拼写或多选的 `question_type` 以及原有 `choice_policy` 随计划一并提交。答题时按当前题目的 `follow_along`、`multi_select`、`meaning_choice` 或拼写题面选择提交格式。跟读提交空字符串 `answer` 和可选的 `follow_along_attempt_id`，省略评测 ID 表示跳过。

迁移 `20261207110000` 清除历史草稿、发布快照及学习投影中的人工多选对照关系和专属目标引用。词条发布 ID、已有题目快照和作答记录继续使用原数据。旧后台随能力字段消失关闭入口，旧请求头仍可随普通编辑请求发送，但提交已下线的关系会被拒绝。迁移仅能回退约束，无法恢复已清除的关系。

多选错项后台准备使用 Rust 的 `MULTISELECT_REVIEW_ENABLED` 和 Agent 的 `TSZ_AGENT_MULTISELECT_REVIEW_ENABLED`。Rust 启用前应先核对 Vocabulary Agent 的服务鉴权和两个多选审核路由。准备时仅发送已发布词义、相关例句和临时编号。审核回执按结构、发布版本、来源版本和档位校验，有效回执只补充候选。Rust 对各来源的候选统一要求具体词义对齐，以及与题干全部已知词义互斥的词典类别证据。独立正项或可靠错项不足时跳过。词条重发或归档恢复后，旧回执失效，仍缺候选时由预览重新排队。新计划和更新来源的预览在排队、审核或等待重试期间提示稍后重新预览。迁移 `20261207112000` 创建可重建的缓存与任务表，回退删除该表。

词义证据迁移创建空投影表。发布按审批范围核对生产使用的 WordNet/COW、SUMO、公开主题来源和实际词典发布版本。准备经验证的 TSV 与同一份 manifest 后，由获准操作人员使用部署候选的脚本，在指定数据库所在主机设置受限的 loopback `DATABASE_URL`，运行 `python3 -B ops/build-multiselect-evidence.py --load-projection <evidence.tsv> --manifest <manifest.json>`。脚本核验摘要，在同一事务中替换数据与证据版本。加载后读回版本与条数，并验收代表性已发布词义和不适用时的缺题。测试专用词表、候选发布和仅存在于回放副本的读法绑定需留在隔离环境。正式版本的词义绑定需在目标词库独立核对。空投影时，组题只能使用既有的有限词典类别证据，依赖正式投影的结构会跳过。

同一审核键的一批任务至多尝试三次。失败耗尽后进入一天冷却。冷却及租约结束后，仍缺候选的下一次有效预览可恢复一次，后台进程不会循环续批。恢复后再次耗尽时保持跳过，词义证据或发布版本更新后可按新键重新准备。

客户端声明 `translation-v1`、服务端配置判定模型后，能力接口公布 `translation_zh_to_en`。预览与创建通过 `translation_mode` 选择独立或混合翻译练习，预览同时返回 `translation_count`。题面的 `translation` 字段提供当前步骤。翻译题使用 `POST /api/v1/me/learning-runs/{id}/questions/{question_id}/translation` 提交首答、改写、重试或查看参考句，每个动作带独立幂等键。轮次用 `translation_summary` 提供独立用词、提示后用词、跳过和未判定计数。

旧客户端沿用原有任务。候选 Web 对旧 API 隐藏翻译选项，因此可先迁移并切换 Rust，再切换 Web。生成翻译数据后，保留能读取翻译快照的服务版本和数据库迁移。可停用模型配置关闭新任务入口，已有题仍可通过规则判定或查看参考句继续。配置与验收见前端主记录 `docs/features/practice-translation/design.md`。

翻译判定由 Rust 单独配置。设 `LEARNING_TRANSLATION_REVIEW_PROVIDER=deepseek` 并在 Rust 服务端提供 `DEEPSEEK_API_KEY`，即可固定使用 `https://api.deepseek.com/chat/completions` 和 `deepseek-flash`。切换前移除原服务的地址、模型、模型列表和密钥配置。只设置密钥不会开启翻译。其他兼容 JSON 的 Chat Completions 服务沿用 `chat_completions`、`LEARNING_TRANSLATION_REVIEW_URL`、`LEARNING_TRANSLATION_REVIEW_MODEL` 和独立的 `LEARNING_TRANSLATION_REVIEW_API_KEY`。两种方式均按同一 Web 契约分别判定译意和目标词用法。

配套发布先更新后端，再启用支持新题型的 Web。发音提示记录写入独立表，旧连接已缓存的学习题查询在迁移前后结果形状一致。新 API 对旧客户端隐藏新计划、拒绝读取新轮次。新 Web 连旧 API 时按已公布能力使用已有题型。产生新题型、作答或提示事实后，保留兼容 schema 与 API，采用前滚修复。

### 私有批次的整题审核

迁移 `20261214050000_private_multiselect_reviews` 增加按私有授权回收的审核版本和操作回执。新批次初始没有投放版本。首版仅供有效私有词表的 B1 美音严格多选使用，要求同一名词结构的两个独立词义、两个其他词条和四组逐义排斥依据。学生接口沿用 `multi_select` 及 `selected_option_ids`。

后台用 `POST /api/v1/admin/lexicon-next/test-resources/multi-select-reviews`，携带管理员鉴权和 `X-TSZ-Test-Run`。需要启用测试回收，操作人员须在测试管理员白名单且具备 `words.access`。批次所有者另需 `words.publish`，指定复核人只能读取和处理分配给自己的待审版本。系统由批次确定学生、词表和发布，客户端不能指定账户或填写任意选项正文。

| action | 请求与结果 |
| --- | --- |
| `workspace` | 批次所有者可读当前批次的版本摘要与可指定的白名单复核人。复核人仅能看到分给自己的待审版本，其他材料及候选名单均不可见 |
| `catalog`、`inspect` | 获取同批候选，再用 `selection` 提交目标词条、结构和两条干扰项释义 ID。返回冻结材料及 `material_hash`。词典 `index` 从 0 开始 |
| `save`、`submit` | 保存时提交预检选择与摘要、覆盖说明、主题理由和每个正误组合的两个释义 ID 及理由。保存生成新 ID，被替代的草稿保留为 `superseded`，送审指定另一位 `reviewer_id` |
| `read`、`approve`、`return` | 按 ID 获取送审版本。撤下版本附带最近的撤题原因 `withdrawal_reason`。普通下架过的投放版本可通过紧急撤销升级处置。通过需复核原材料摘要、按原顺序回传 `confirmed_pairs` 并填写意见。退回后修改另存新版本 |
| `publish`、`withdraw` | 所有者显式投放。普通下架用 `ordinary`，紧急撤销用 `combination` 或 `structure`。解除紧急撤销需在撤销后新建并复核纠错版本，再在投放请求的 `clear_blocks` 列出本题所有匹配的撤销版本 ID（单条也兼容 `clear_block`） |

写操作使用 `request_id`，状态变更同时携带 `id` 和 `revision`。同一操作者的相同请求重放原回执。400 表示材料或输入不合格，403 表示权限不足，404 表示授权或版本不可用，409 要求核对请求键或刷新版本。撤销后禁止再发对应组合或结构，对解除前的轮次，紧急撤销的未答题仍不能提交。已作答事实按原题保留。回退先停止投放，保留可识别撤销记录的后端，存在审核记录或回执时 down 会拒绝执行。

#### 推荐制题

迁移 `20261214060000_private_recommendations` 随原有私有授权回收反馈及版本差异。Rust 开关 `PRIVATE_RECOMMENDATIONS_ENABLED` 默认关闭。启用时须指定 `PRIVATE_RECOMMENDATIONS_RUN_ID`，仅该批次可使用推荐，同时仍受测试名单、有效期、词库及所有者权限限制。Admin 读取 `workspace.recommendations_enabled`，仅所有者可扫描和推荐。旧接口缺能力字段时继续使用手动流程。停用推荐后仍执行已登记的语义争议和撤销限制。

| 同一路由的 action | 输入及行为 |
| --- | --- |
| `scan` | 只读汇总本批词数、学习单元、可练数、同结构去重后的自动题与已审题、已有版本、待检查结构、暂缓项及缺口。工作秒数汇总来自成功保存、通过和退回命令 |
| `recommend` | 传 `target`（`target_entry_id` 与 `structure_id`）。返回至多三组 `suggestions` 与排除计数。每组含 `material`、`material_hash`、覆盖草稿、可空的主题及匹配线索。没有具体主题线索时保留人工核对 |
| `replace` | 传原 `selection`、`material_hash`、`keep_definition_id`、本次已换出的 `excluded` 释义 ID。沿用原槽位，校验两条干扰项及组合，空集合时保留原稿 |
| `feedback` | 按 `request_id` 和 `target` 记录 `defer / resume`。标记 `unrelated / dispute` 还需完整 `selection`、`material_hash` 和 `definition_id`。争议针对目标发布、结构、词形与具体候选词义，影响新发题。主题反馈只影响推荐 |

另存可传 `previous_id`，复核人仅看到当前版本和 `changes` 中的覆盖、主题及从零开始的变化格序号。可选的 `recommended` 记录选材来源，`work_seconds` 记录本次前台有效操作时间。复核人可在退回时指定 `dispute_definition_id`。只有争议之后新建且通过独立复核的版本可以在投放时显式传 `clear_disputes=true` 解除匹配争议。若另有紧急撤销，仍须同时满足原解除条件。推荐不调用 Agent、写公开投影或改变学生答题协议。

## 词库 V3

词条读写使用 `schema_version=3` 与原生 V3 结构；新代码不采用历史 V2 `base_form + slots` 模型或旧向导。发布、归档、恢复、回退、共享例句与节点引用约束见[词库模型](word-data-model.md)及 OpenAPI。

能力不仅取决于端点是否存在，还取决于权限、配置、当前实体状态与响应中的 `capabilities`。不得从旧文档中某次“已上线”或“本地候选”的描述推断当前环境状态。

### 富文本斜体

核心与 V3 富文本注解增加 `{ "type": "italic", "start": 0, "end": 3 }`，范围使用 Unicode 码点，与既有标注一样校验非空、越界、跨段和总量，并合并相邻或重叠斜体。通过既有 JSONB 和发布快照持久化，无数据库迁移；斜体与加粗不改变合成正文、音素、停顿或 SSML。

配套前端同步 OpenAPI、严格 runtime schema、wire 类型和编辑器；需求与兼容性记录在前端 `docs/features/grammar-editor-formatting/`。新版本可读取旧数据；旧前端的严格注解 union 和旧后端枚举都拒绝斜体。应在暂停相关编辑写入的窗口升级读写两端并刷新旧页面，确认所有消费者可读新格式后再恢复斜体写入。存在斜体数据后，不能直接回退不支持该注解的前端或后端，也不能通过丢弃注解来回退。

语法词形候选沿用成分目标搜索能力，运行环境须开启 `SMART_LEXICON_V3_SENTENCE_TARGET_DISCOVERY`（默认关闭），并满足既有 read、edit、projection、sentence_associations 开关；缺少时返回 503。该运行开关与斜体存储互相独立。

### 词形拼写展示标注

common、uk、us 词形变体新增可选且不可为 null 的 `spelling_rich`，仅接收 RichText V2 的斜体和连读。正文必须等于规范化后的 `spelling`；纯文本继续用于搜索、引用和语音合成，公共词单投影不扩字段，无数据库迁移。

旧调用省略字段时，稳定变体和最终拼写未变则保留已有标注，拼写变化则移除旧标注；显式同正文空 `annotations` 才表示清除。统一拼写的英美两侧需要等价标注，比较规范化后的内容及默认连读端宽。

新客户端在所有完整词条/历史/命令响应接口发送 `X-TSZ-Spelling-Markup: v1`，后端才返回 `spelling_rich`；缺头或未知值返回省略该字段的旧视图，响应带 `Vary: X-TSZ-Spelling-Markup`。投影仅作用于 handler 的响应副本，数据库、publication snapshot、幂等 canonical cache 与输入校验不变。旧客户端省略未改拼写的标注时，服务端继续保留它。能力头不参与幂等 hash，同一个命令可按重试者能力投影。先发布兼容后端，再发布带能力声明的前端并开放编辑，不要求人工保证所有旧标签页已刷新。首笔 rich 数据保存后只能回退到仍支持该字段的兼容后端，不能通过删标注实现无损回退。

配套需求、设计及验证记录集中在前端 `docs/features/spelling-pronunciation-markup/`；最终交付时明确浏览器验收与配套版本的实际状态。

### 每条发音的英美合成候选

`synthesis.uk`、`synthesis.us` 分别保存英美 IPA、UPS 与可选逐词边界；`alphabet`、`use_spelling` 仍是一组共用来源选择。词形的地区或音标通用规则不限制这两套候选。

旧顶层合成字段继续读取，按已记录的 locale 或明确的词形地区保留归属；通用词形的未确认旧音素不能自动借给任一口音。无数据库迁移，历史发布快照不改写。

发布顺序：先部署能读取新契约的前端，保持 `VITE_AZURE_PRONUNCIATION_INPUTS=false`；再替换后端，确认并刷新旧管理端页面后启用新录入。新前端可以读取旧响应，但旧后端会拒绝双口音写入；旧前端能继续读未新增字段的记录，但严格 runtime schema 会拒绝已保存的双口音记录。

保存双口音记录后，不支持直接回退到不能读取新字段的旧前端或旧后端。回退时先停止新录入，保留兼容读取版本；任何历史数据转换须另行验证，不通过清空候选来回退。

### 关联词与成分候选

- `GET /api/v1/admin/lexicon/entries/related-search` 只搜索未归档词条的当前发布内容。查询串携带 `include_drafts` 会返回 HTTP 400，包括传入 `false` 的情况。
- `POST /api/v1/admin/lexicon/entries/component-targets/search` 默认搜索未归档词条的当前发布内容。请求体设置 `include_drafts: true` 可同时查已保存的草稿节点。设置 `draft_only: true` 只查当前已保存草稿，适用于共享例句选择词形和词义，草稿候选省略 `publication_id`。

POST 的游标随查询与草稿范围绑定，切换范围后从首页重新查询。默认发布范围兼容原发布游标。已保存的草稿引用仍可按目标 ID 回显，保存与发布各自校验引用资格。 [请求 DTO](../src/lexicon/dto/operations.rs) · [处理器测试](../tests/lexicon_handler.rs)

### 同原形词条创建与标注

同名空草稿在列表中可查询，也参与数字标注分组；`existing_draft_id` 只提供打开入口，不阻止创建独立词条。
创建请求删除 `homograph_reason`，不再校验或写入区分说明；历史审计不变。
`MatchedEntryContextV3.created_by_name` 为必填创建人姓名，标注冲突与匹配页面共用该结构。
前端须从本次 OpenAPI 同步严格 runtime schema。检测缓存使用 `lexicon:detection:v3:`，匹配快照使用 `lexicon:surface-snapshot:v3:`；旧在途检测与快照失效，重新检测即可。
历史检测快照的主词回填只读取主词推导字段，不解析匹配页面上下文。

旧前端会拒绝新增响应字段或发送已删除请求字段；新前端也不能消费旧后端缺少姓名的冲突上下文，且旧后端仍有同名空草稿阻断。
两种混合版本都不能完成本次创建流程，不能在线任意滚动发布。后续发布须在暂停词库创编的维护窗口切换配套前后端并刷新页面，再验收恢复；单端回退同样不受支持。
本次无数据库迁移，不修改登录或会话协议。

### 专题入口

- [词性配置](part-of-speech-config-design.md)、[对象存储](object-storage-design.md)、[IPA/UPS](ipa-ups-integration.md)。
- [词库领域重构记录](features/lexicon-domain-refactor/)保留各批次决策与验收背景，不作为实时部署状态。
- [功能设计目录](features/)记录需求和演进过程，不应覆盖当前 schema、路由或权限检查。

## 联调验收

按实际消费者对齐配套提交、共享包版本及生成契约，核实身份、权限、代理、mock 和数据隔离。在真实链路验证完整操作、错误分支及并发修订号，有持久化的操作用新请求确认结果。按实际部署的 Web、Admin 或 Agent 版本验证两种过渡组合和回退限制，分别记录代码验证、联调及部署验收。 [配套发布清单](../.agents/skills/contract-sync/references/paired-release.md)

## 权限标签颜色

`PermissionTag.color` 在目录、标签列表、创建结果和成员变更结果中返回，已有标签由迁移赋予 `default`。创建及 PATCH 请求可省略 `color`，保留旧管理端的写入行为；新值只接受预设色或不透明 `#RRGGBB`，HEX 按大写存储。修改颜色使用现有 `expected_version` 冲突控制，不改变标签成员或管理员授权。

配套管理端先同步本仓 OpenAPI，再按后端 → Admin 顺序发布。旧管理端可以读取新增字段并继续发送无颜色的请求；新管理端若先连接旧后端，携带 `color` 的写入会因严格请求 DTO 被拒绝。已运行的旧后端查询可忽略新增列，但旧二进制重启时 SQLx migrator 会因缺少已应用的迁移版本而拒绝启动，不可直接回退旧制品。回退自定义色约束会将现有 HEX 颜色改为 `default`，也不是无损回退。

## 教师班级与校区

路径前缀为 `/api/v1`。列表支持 `q`、`page`、`page_size`，默认第 1 页、每页 20 条，最多 100 条，响应为 `{items, total}`。

- 已认证教师通过 `POST /teacher/classes` 创建班级，提交 `name` 和可省略的 `campus_name`，成功返回 201。班级名称去两端空白后限 1 到 50 字。校区名称为可空文本，去两端空白后最多 50 字，允许同名，空字符串按 `null` 保存。
- `GET /teacher/classes` 按名称、班级码或校区名称搜索本人班级。`GET /teacher/classes/{id}` 读取班级。`PATCH /teacher/classes/{id}` 仅更新当前班级的 `campus_name`，必须提供字段，传 `null` 或空白可清空。其他教师的班级返回 404。
- 学生查码、申请和列表也返回可空的 `campus_name`，Web 将该字段显示为「学校名称」。原校区目录接口已移除，迁移会把已有目录名称复制到各班级，保留班级 ID、班级码和关联数据。
- 已认证教师可通过 `GET /teacher/classes/name-suggestions` 查询名称。传 `kind=school|class`、至少 2 个有效字符的 `q`，查询班名时可附带 `school_name`。结果 `items` 仅含最多 8 条名称。默认只查询本人班级。开启 `CLASS_NAME_SUGGESTIONS_SHARED` 后，联想可使用其他已认证教师的学校名称和同校班名。学校留空或未匹配时，班名取自本人。按教师每分钟限制 120 次，失败时 Web 继续允许手填。

此版本与依赖 `campus_id` 的旧 Web 及校区管理页需要配套切换。旧目录表和关联列暂留，已新增班级或修改名称时，迁移回退会拒绝丢弃文本数据。按配套发布流程验证目标版本及恢复方案。

### 班级学习与教学任务

新版创建与回读规则见 Web 仓 `docs/features/teacher-classes/assignment-design.md` 和 `docs/features/practice-by-skill/plan.md` 阶段 8。迁移 `20261220110001` 至 `20261220110004` 分别覆盖接收范围、教师报告、独立补练和听写打卡。先升级支持双版本的 Rust，再升级 Web。旧任务保留原规则，有新版数据时不得回退到不认识它的版本。

- 教师以 `x-tsz-class-task-types: v2` 获取 `GET /teacher/task-question-types`，仅当声明 `assignment_version: 2` 才开启新版。学生使用 `X-TSZ-Learning-Capabilities` 中的 `class-task-v2` 及既有练习配置能力发现 `class_task_v2`。新版使用同一班级版本头读取列表、详情、学情、每日概览、题面、音频和补练。未协商时不返回无法解析的新作业。
- `POST /teacher/tasks/preview` 接受 `mode=estimate` 或 `confirm`。整班用 `class_ids`，指定学生用 `member_ids`，未用的数组传空。每日题量 1–999，正式确认需要成对日期。长期的日期和每日题量都传 null。题型上限 6，`minimum_counts` 按每人整轮预检。分组以等级和口音为准。确认页用该次预览的 `sources` 展示词表名称、作者、词数、私密状态和自定义词数。用 `POST /teacher/tasks/preview/members` 加原输入和版本分页查看接收与排除名单。
- 正式确认成功才有可发布指纹。`POST /teacher/tasks` 去掉 mode，提交同一份草稿、指纹、幂等键和 `confirm_partial`、`confirmed_private_class_ids`。重放必须使用原键原请求。名单、来源或学习日变化时，`revision_conflict` 要求重新预览。收到 `idempotency_conflict` 时先核查已发布任务，禁止自动换键重发。未收到定向作业的同班成员不可见简介。教师用 `POST /teacher/tasks/{id}/end` 加报告版本与幂等键提前结束，保留已交成绩。
- `/me/class-tasks/{work_id}` 下的 `questions/{question_id}/dictation/audio` 按本次执行和当前题授权。`remedies/next` 与 `remedies/{remedy_id}/answers`、翻译、取音及跟读子资源使用独立补练身份。展示批次最多 20 题，不影响老师设置的每日上限。长期任务完成后允许再补练 7 个完整学习日，每日任务以截止日为准，当前授权失效即停止。补练与改写不改首答。

所有路径同样以 `/api/v1` 为前缀，具体字段见本仓 OpenAPI。教师端只读写本人班级，学生侧使用绑定手机号的学生身份。成员 ID 标识一次申请及其获批后的在班期间。教师不能查询学生个人任务。

- `GET /me/classes/lookup?code=…` 核对班级，`POST /me/classes/applications` 显式提交，`GET /me/classes` 查看各班最近状态。查码和提交共用每账号每分钟 20 次限制。待审及在班期间重试返回现状。
- `GET /teacher/classes/{id}/applications`、`POST /teacher/classes/{id}/applications/{request_id}` 查询和审批，`GET /teacher/classes/{id}/members` 支持姓名搜索和 progress、accuracy、answered、joined 排序。成员路径支持 DELETE 移出和 GET 查看班内学习，传 `task_id` 限定另发作业。
- Web 主记录 `docs/features/teacher-classes/wordlist-picker-design.md`：`GET /me/wordlist-library/{space}` 可传 `include_descendants=true`，仅正常目录下的文件夹附 `descendant_wordlist_ids`（包含未加载子目录）。`POST /teacher/classes/wordlist-selection` 接收 `expected_version` 和 `node_ids`，仅认证教师本人自建目录，去重后最多 100 份。存在不能新分享的词表时返回 `unshareable_wordlist_ids`，客户端排除班级已有项后整批校验；原个人展开与另发作业仍最多 5 份。`POST /teacher/classes/wordlist-matches` 传 `wordlist_ids`（1–100 份本人词表，不重复），沿用班级搜索分页参数，仅此请求返回各班 `matched_wordlist_count`，只计固定任务。两者只读；添加时按班重读后仅追加缺失 ID，保留原顺序和授权，不刷新旧来源。先 API 后 Web，旧请求不增加响应字段。
- `GET /teacher/classes/{id}/wordlists` 读取固定长期学习范围，追加 `/{wordlist_id}` 查看班内汇总。向 `/wordlists/preview` 提交完整所选 ID、需同步的 ID 和当前版本，确认后 PUT 到原词表集合。空集合暂停固定任务。本人可分享私密草稿只在本任务授权范围内可练，不能借班级访问作者备注。
- `GET /teacher/tasks` 和 `GET /teacher/tasks/{id}` 支持 `class_id`。旧版另发作业按 `POST /teacher/tasks/preview` → `POST /teacher/tasks` 发布，包含每日或长期、拼写或混合、目标班级和 1 至 5 份来源。预览后保存操作必须附带预览指纹及唯一请求键。409 版本变化应重新加载，网络不确定时按原键原请求重试。
- `GET /me/class-tasks` 按页读取学生个人执行记录，`GET /me/class-tasks/{id}/next` 按现有授权获取下一题，`POST /me/class-tasks/{id}/answers` 提交题目 ID、答案和唯一请求键。每日沿用北京时间 04:00 边界。跨班重复接收只生成一份执行记录，最后一条来源失效时停止作答。
- 本批新增 `20261214020000` 迁移，依赖首期班级表。有班级申请或任务后拒绝 down。先发布 API，前端恢复时保留已有任务与作答表。不能用旧二进制直接重启已升级的库。

### 学生班级详情与退班

本组路径均以 `/api/v1` 为前缀。读取前核对学生资格、学习设置和本次获批记录，未加入和不存在的班级都返回 404。响应禁止缓存。任务、词表和成员列表接受 `q`、`page`、`page_size`，返回筛选后的 `total`，页签总数取班级详情。

- `GET /me/classes/joined` 返回全部在班记录。`GET /me/classes/{class_id}` 返回单班及本次 `membership_id`。教师资格或账号暂停时 `active=false`，隐藏班级码、校区、教师名和计数，子资源返回 404，保留退班入口。
- `GET /me/classes/{class_id}/tasks` 和 `…/tasks/{task_id}` 返回目标班级内的作业，包含仍启用的固定任务。仅关联本次收到的执行记录，整班作业未分配时 `work` 和 `daily_count` 均为 null。定向作业无有效接收关系时不返回记录。列表按状态、主进度、发布时间和 ID 排序后分页。只读详情不取题，练习继续使用 `work.id`。
- `GET /me/classes/{class_id}/wordlists` 和 `…/wordlists/{wordlist_id}` 读取固定任务授权版本与本人覆盖情况。`interaction` 可为 `none`、`own`、`platform` 或 `public`，互动仍走原词表接口。来源失效时只返回占位，已移除的来源返回 404。
- `GET /me/classes/{class_id}/members` 按 `sort=progress|accuracy` 对全班固定任务排名，默认按进度。比例使用 0 至 100 整数，无分母时为 null。并列名次和 `my_page` 均基于筛选前的全班顺序。
- `POST /me/classes/{class_id}/leave` 提交 `membership_id`，成功及同次重试返回 204，旧请求不能结束新入班记录。最后一条授权结束后保留学习历史，其他班仍授权的执行记录可继续。

本次无迁移，原有教师、申请及个人练习接口保持兼容。先发布 API，再启用配套 Web。回退 API 前先回退 Web。主记录见前端仓库 `docs/features/teacher-classes/student-detail-design.md`。

## 2026-09-28：第五批教师认证与身份

本批是同账号新增教师身份，学生身份与既有数据保留，不创建第二个账号。浏览器按用户 ID 保存工作台偏好，不修改 JWT、refresh 或用户全局 `last_active_role`；该偏好不授予任何权限。撤销以数据库资格为准，不等 access token 过期。前端在重新核验、聚焦或进入教师路由时发现撤销后回到学生工作台；离线页面不保证即时变化。

### 接口与权限

以下路径均以 `/api/v1` 为前缀，字段以本任务 `docs/openapi.json` 为准：

- `GET /me/teacher-certification`：本人资格、最新申请与材料元数据。
- `POST /me/teacher-certification/files?kind=...`：鉴权二进制上传，实际 `Content-Type` 为 JPEG/PNG/WebP 图片 MIME；每张最多 10 MiB，解码尺寸不超过 8192×8192。
- `GET|DELETE /me/teacher-certification/files/{id}`：本人读取／删除未提交材料；已提交材料不能删除。返回元数据不含对象 key 或公开 URL。
- `POST /me/teacher-certification/applications`：姓名、联系方式、说明、身份证正反面、学历和语言证明全部必填；后两类各 1–10 张。待审／已认证时拒绝重复提交（409）。
- `GET /me/teacher-certification/applications/{id}`：本人历史申请，不用最新申请代替通知关联的旧申请。
- `GET /me/notifications`、`PATCH /me/notifications/{id}/read`：本人分页通知与幂等标已读。可选 status=unread 在分页前筛选，total 为筛选结果数，unread_count 为本人全局未读数。PATCH /me/notifications/read-all 原样传入列表的 {read_before}（跨页最新创建时间，保留微秒），只更新本人该时间及之前尚未读的通知，返回 {updated}。详见 tsz docs/features/notification-center/README.md。
- `GET /me/notifications/events` 使用本人 Bearer 鉴权，返回 `text/event-stream`。收到 `ready` 或 `changed` 后从列表接口读取最新状态，事件不含通知数据。连接结束重连，无法建立时保留轮询。依赖迁移 `20261218230000`。

公开个人词表互动通知（前端主记录：tsz `docs/features/wordlist-notifications/README.md`）：新增 `wordlist_liked`、`wordlist_tipped`。点赞仅新增关系时通知作者，取消不通知；投币每笔成功交易通知一次，幂等重试不重复。通知与业务同事务提交，历史事件不补发。响应按需返回 `wordlist_id`、`wordlist_name`、`actor_name`、`amount`（正整数字符串）；无关联值时省略，原教师通知形状保持不变。名称在读取时关联当前对象，删除后不保留名称快照。复用原未读统计与标已读接口，前端标签页按现有轮询/聚焦刷新提示。先发布能展示新增 kind 的前端，再发布后端；新增通知存在时迁移 down 明确拒绝，回退应用须保留迁移与通知数据。

- `GET /admin/teacher-applications`、`GET /admin/teacher-applications/{id}`：需要 `teacherapply.access`；列表支持 page/page_size/status，返回姓名、联系方式、认证说明及审核/撤销结果。详情的 files 按材料权限筛选。
- `GET /admin/teacher-certification/files/{id}`：身份证正反面需要 `teacherapply.read_identity`，学历/语言证书需要 `teacherapply.read_certificates`，二者均依赖 `teacherapply.access`。按数据库 kind 鉴权，材料必须已关联申请，交付字节前复核撤权。用户管理的 `users.read_identity` 仍是独立入口。
- `POST /admin/teacher-applications/{id}/review`：需要 `teacherapply.review`，支持 approve/reject，驳回必须填写原因。
- `DELETE /admin/users/{id}/teacher-certification`：需要 `teacherapply.revoke`，必须填写原因；支持没有申请记录的已认证用户。

普通管理员只从用户列表／详情查看认证状态，以上管理接口均拒绝其访问。审核、资格变动、角色成员关系及站内通知同事务提交；重复审核返回 409，不重复发通知。驳回、撤销允许重新申请，保留历次记录。材料响应为 `Cache-Control: no-store`，前端使用 Blob URL，切换账号或卸载时释放。

### 私有存储与回退边界

配置空间名为 `teacher-certification`，完整配置示例见 `.env.example`。未配置或配置为 public 时材料服务拒绝操作，不降级为公开存储。`PRIVACY=private` 只是应用策略，**不等于 OSS bucket ACL 已验收**：上线前必须核对独立私有 bucket／root、最小 RAM 权限、匿名读取拒绝、服务重启后的材料持久可读。勿复用公共图片 CDN。内存适配器测试不能证明这些外部条件。

未提交材料 24 小时过期；每分钟回收无申请引用的过期、待删及注销账号材料。正在上传的材料保留记录，直到上传结束或过期，删除失败保留 `delete_pending` 供后续重试。真实证件只用于获授权的环境，本地验收使用明确标记的合成测试图片。

先发布新增迁移和后端接口，再发布新前端；新前端不支持旧后端缺失的认证接口。旧前端原占位申请接口仍不可用，发布间隙不承诺申请入口可用；原登录／刷新协议未变。迁移 down 在已有认证申请、材料或通知时明确拒绝，防止删除存储追踪记录；此时回退应用但保留新增表，不能强制清空认证数据来回退。

## 2026-10-06：B1b 注销申请与连续 72 小时等待

- `GET /api/v1/me/account-deletion` 返回最新申请（无申请为 `null`）、当前十进制字符串余额、声明版本/正文和服务器时间。
- `POST /api/v1/me/account-deletion` 使用本人渠道验证码、`expected_coin_balance`、主动的 `confirm_deletion`/`waive_balance`、`consent_version` 与 UUID `idempotency_key`，返回 202 及持久申请。相同意图重试返回原申请，不重新消费 OTP，不重置截止时间；不要自动 refresh 后重放验证码错误。
- `POST /api/v1/me/account-deletion/{id}/cancel` 仅在服务端截止前撤销本人申请，恢复原余额。申请成功不清会话；登录不会自动撤销。待注销钱包拒绝所有收支，零余额也等待连续 72 小时。
- 旧 `DELETE /api/v1/auth/account` 固定拒绝为 409 `account_deletion_upgrade_required`（无效会话为 401），不消费验证码、不删号、没有 204 成功分支。
- 到期以数据库锁后 `clock_timestamp()` 判定；登录、refresh、旧 token 与敏感写入立即拒绝。持久 worker 每 30 秒扫描，忙碌/失败申请持久退避 60 秒；物理清理可稍晚，不能显示“所有数据已删除”。
- 金额或声明内容在失败恢复查询中发生变化，也必须清除旧勾选并重新签署；不能只依赖特定错误码。新前端访问旧 API 的 404 显示不可用，绝不回退旧 DELETE。
- 推荐先发布不回退旧删除路径的新前端，再发布 B1b 后端。过渡期新流程可能暂不可用；旧客户端在新后端也不能绕过等待。一旦保存任意申请/签署记录（含已撤销、零余额），不得回退到忽略等待期的旧后端，down 会拒绝删除证据。
- B1a/B1b 尚未接入真实人工入账；B2 才增加业务权限、审计、人工入账/冲正与钱包页面。具体本地验收见前端任务目录 `docs/features/coins-system/b1b-acceptance.md`。

## 2026-10-06：手机号基线上的天生币与词表整包

本批同时引入币账本/双端钱包、72 小时注销、人工入账与冲正、邀请归因、词表审核公开和投币；保留 main 的手机号绑定与验证码登录。未绑定账号的业务接口返回 `403 phone_binding_required`，`/me`、联系方式安全及新注销查询/申请/撤销继续使用 SessionUser，注销逻辑到期后统一 401。公开词表读取不要求认证。`MeResponse.learning_settings` 保持必填且可 null。

整包发布顺序为后端 → Web → Admin，覆盖上节针对单独 B1b 的历史顺序建议。新邀请表单先于后端发布会被旧注册接口忽略归因，因此不能先开放新前端。后端先发布后，旧客户端的立即注销请求明确返回升级错误，不消费 OTP、不删号；用户须刷新到新 Web 使用 72 小时流程，不能承诺旧注销入口无缝可用。

目标迁移区间为 `20261002000000 → 20261006050000`（六组迁移）。已在隔离库验证空业务数据时整段可撤回，出现新增币账后整段回退拒绝且不留下部分 down。真实部署仍须重新核对目标版本、数据守卫、精确 main/CI 和制品；有签署、账目、邀请或词表内容后不得强制 down。邀请奖励默认关闭，生产数量未配置时不发币。

## 2026-10-09：释义与例句视觉格式

核心与 V3 富文本增加 `{ "type": "bold", "start": 0, "end": 3 }` 和 `{ "type": "underline", "start": 0, "end": 3 }`，沿用 version 2 与 Unicode 码点 `[start,end)`。与 italic 一样校验非空、越界、跨段及总量，合并同类相邻/重叠区间，不合并不同格式。格式可与音标、连读、停顿交叠；通过既有 JSONB 和发布快照保存，无数据库迁移。

这两类注解只影响展示，不借用语法教学 emphasis 分类，不改变 SSML；完整 annotations 仍参与语音缓存指纹。前端需同步 OpenAPI 快照、严格 runtime schema、wire 镜像及编辑/收起/阅读渲染。

客户端按请求声明 `X-TSZ-Sentence-Formatting: v1`。完整词条、共享例句（含发布历史）、公开/个人/审核词表内容均在响应边界协商：缺省或未知值隐藏 V2 bold/underline，保留 italic、发音标记、正文和关联；只投影响应副本，不裁剪存储、快照或幂等缓存。响应设置对应 Vary；词条同时保留拼写能力的 Vary。能力头不参与请求摘要，跨客户端重放同一幂等命令仍返回各自表示。

旧客户端替换词义或独立例句时，若当前内容已有新格式，后端在权限、行锁和 revision 核对后拒绝。词条使用既有 422 validation/meanings_storage_unsafe 提示刷新；独立例句使用 400 invalid_request_body 的中文 detail。本地输入保留，拒写不更改内容、关联、revision 或审计。普通词形修改保留服务器格式；删除带格式的 POS 时旧客户端必须更新。无新格式的旧写仍可用，新客户端可显式修改或清除格式。

先部署兼容后端并验收，再发布声明能力的读取客户端和 `DEPLOY_SENTENCE_FORMATTING=true` 后台。无需人工确认全部标签页更新。已有新数据后回退应关闭写入口，保留兼容后端和读取能力，不回退旧 DTO。无新增数据库迁移。

## 权限名称与边界（禅道 #125–#127）

主记录在拆仓前的 `tsz/docs/features/permissions-125-127/README.md`。本批按当时的上线前基线设计。迁移删除 `teacherapply.read_sensitive` 和 `lexicon_settings.edit` 的管理员及标签引用，不映射新权限，down 清除拆分权限且不恢复已删除授权。

词性配置查看使用 `lexicon_settings.access`；新增/编辑基本词性、细分词性、词形变化分别需要 `edit_basic`、`edit_sub`、`edit_forms`。细分词性和词形变化删除需要 `lexicon_settings.delete`；基本词性删除仅限超管，仍受引用和 revision 限制。词条/例句编辑的辅助目录读取维持原规则。前后端同步更新，不支持混用版本。

## 用户词表公开申请人工审核（2026-10-14）

历史已公开词表保持公开，后续 `/me/wordlists/{id}/publish` 与 `/review-requests` 均提交人工审核申请，返回 pending，不再自动批准。待审仍仅作者可见，审核通过后公开。管理查询新增可选 `review_state=none|pending|approved|rejected`，筛选在分页前生效。新前端筛选需先发布新后端；回退旧后端会恢复自动批准行为。

跨仓主记录位于前端仓库 `docs/features/wordlist-publication-review/README.md`，本次无需数据库迁移，不修改历史审核记录。

## 2026-10-16：C 端 Excel 导入匹配

新增 `POST /api/v1/wordlists/import-matches`，需登录且绑定手机号。每批 `words` 为 1–100 个词汇，每词归一化后 1–200 字；按原顺序返回 `items`，每行含 `status: matched|ambiguous|unmatched` 与最多三个轻量 `candidates`。只对当前有效发布做精确匹配，同一词条的方言/多词形去重；候选在锁等待期间发生变化时该行不自动绑定。此接口不写词表。

模板、文件解析、预览修正和用户确认在 C 端；保存复用已有创建/更新接口，不新增自定义词或迁移。主记录位于前端仓库 `docs/features/wordlist-excel-import/design.md`。后端先更新再开放新版 Web；旧端点响应保持不变。完整候选链路已在任务隔离环境验证；本次没有合并或部署。

## 每日登录奖励（2026-10-17）

新增 `POST /api/v1/me/coins/login-reward`，空 JSON 对象；C 端已绑手机账号按北京时间 04:00 业务日每天固定 1 币。重复请求返回同一 operation_id，不影响原登录、钱包和学习响应。金额与日期只由服务器决定；后台管理员不参与。Web 仅在打开、返回或交互时尝试结算，静置跨日不发。服务端 `LOGIN_REWARD_ENABLED` 默认 false，需全部实例配置后重启，关闭时新结算返回 `reward_disabled`，已到账记录不撤销。

学习奖励已确认 10 个去重单元发 5 币；`ops/enable-learning-rewards.sql` 为两种奖励共同排期到下一业务日，已有政策时拒绝覆盖。新增迁移 `20261017080000` 允许保留暂停记录后，同日再次完成任务追加一次学习到账记录；读接口不补发，过去日期不补发。存在同日恢复记录时 down 拒绝回退，旧二进制不作为新 schema 可回退组合。需先后端再 Web，配置政策属于发布步骤；本次没有对线上执行配置。主记录见配套前端 `docs/features/coins-system/daily-login-reward.md`，不在后端重复维护需求与验收台账。

### 有效邀请奖励（2026-10-18）

注册成功不再直接发币。启用奖励时，新归因进入 `pending_qualification`（已发金额 `"0"`）；受邀者绑定手机号并首次成功结算每日学习奖励时，邀请人一次性获得注册时约定金额（本批批准 10 币）。重复学习、跨日、重放不再发放；历史终态不补发。邀请人不可用或结算时停奖记终态，技术失败与最后一题、学习奖励一同回滚。

首次发布时先由前端支持新增状态，再部署后端。两端验收完成后才开启奖励。新增 `20261018060000` 迁移保留候选归因和历史流水，存在候选记录后拒绝 down，启用后禁止回滚到注册即发奖的旧逻辑。主记录见 tsz 仓库 `docs/features/coins-system/qualified-invitation-rewards.md`。

### 词表删除后的在途学习宽限（2026-10-18）

管理员删除或作者移入回收站后，公开词表立即停止新阅读、新任务和新轮次；删除前已开始且未完成的轮次可继续完成，完成后任务自动归档。宽限固定 7 天并写入 `wordlist_deletion_events`；只有删除前仍为 `published` 的词表产生宽限，恢复词表不会撤销已产生的宽限，管理员 `withdrawn` 治理下架会立即终止已有宽限。日任务仍受当天窗口限制，长期任务最多使用宽限截止。

新增 `GET /api/v1/admin/wordlists/{id}/delete-impact`（权限 `wordlists.delete`），返回可继续轮次、涉及任务/用户及没有可继续轮次的任务数。删除事务内写入 `wordlist_deleted` 站内通知；通知正文含宽限截止时间（北京时间）。迁移 `20261018070000` 新增删除事件表并扩展通知 kind；down 在已投递 `wordlist_deleted` 通知时拒绝回退，需要先归档通知；成功回退会删除事件表，在途轮次按旧逻辑失效。后端迁移与代码需配套发布；前端通知 kind 和影响预览可先行兼容。主记录位于 tsz 仓库 `docs/features/wordlist-deletion-grace/design.md`。

## 自定义词汇语音与保存扣费（2026-10-23）

跨仓主记录在 tsz `docs/features/wordlist-custom-audio/design.md`。每个选择生成语音的自定义项收 2 天生币，包含英式 Sonia、美式 Aria 各一条；保存事务同时写内容、任务及一笔总扣款。已有同项同词面的 ready/处理中任务不重复收费；后台最终失败或未交付前删改退款一次。

- `POST /me/wordlists`、`PUT /me/wordlists/{id}` 顶层可选 `audio_generation: { item_ids, expected_cost }`；金额为十进制整数字符串。编辑生成必须带新增的 `idempotency_key`，同键同请求回放先于版本校验。缺省字段省略，不改变历史创建哈希和文本响应。
- `GET /me/wordlists/{id}/custom-audio?item_ids=<逗号分隔UUID>` 返回 `{items:[{item_id,job_id,word,status,locales}]}`，每次最多100项；状态 `queued/processing/ready/refunding/refunded`。公开 `/wordlists/...` 仅 ready；后台当前和审核请求路径分别按当前项、固定审核引用鉴权。对应 `/{item_id}/{locale}` GET 返回短期签名 URL（en-GB/en-US）。对象键不对外返回。
- 费用重算不一致返回409 `word_list_audio_cost_changed`，余额不足返回既有 `coin_insufficient_balance`，均整体回滚。同步语音准备失败的 `speech_provider_unavailable/speech_storage_unavailable/speech_voice_not_found` 明确未保存未扣款；未知网络结果必须原键重试，不能删生成命令自动降级。
- 失败退款使用 `wordlist_custom_audio_refund`，消费为 `wordlist_custom_audio`。申请注销存在未结算任务时409 `account_deletion_unsettled_audio`，保持钱包开放直到生成/退款结算；管理员禁用不阻止原收费补偿。
- 迁移 `20261023090000` 保存任务、对象尝试、审核引用及编辑幂等回执。存在任务/回执时down拒绝破坏性回退；后台worker必须持续结算，不能直接回滚到没有worker的旧版本。先后端再前端；本任务未部署。
- 新音频使用现有 `audio` 私有存储空间，要求启用 Azure Speech 和默认声音目录。在线临时验收使用 `X-TSZ-Test-Run` 与显式用户白名单，任务保存run并由worker恢复存储范围，不写普通前缀。

## C 端词表自定义词汇（2026-10-18）

跨仓主记录在 tsz 的 `docs/features/wordlist-custom-vocabulary/design.md`。本次补齐文本创编、Excel 追加、阅读和人工审核；语音及自定义出题不在本批。自定义项保存在词表内，不写平台词库，也不自动按词面改绑。

- 读取个人/公开/后台当前及审核内容、编辑快照、可用数量时声明 `X-TSZ-Wordlist-Custom-Items: v1`。新表示含稳定 `item_id`；自定义项的 `entry_id` 为 null，另有 `custom_word: { word, definition }`。平台项的 item_id 与 entry_id 相同。可用数量的 `custom_count` 表示自定义项数量；这些项可用于下文的词表练习与拼写回退。
- 创建仍使用 `/me/wordlists`：每项提供平台 `entry_id`，或自定义 `item_id` 和 `custom_word`；备注字段沿用现有规则。词面 1–50 字、释义 1–200 字、注 1000 字，总数仍为 1–10000。
- 更新 `content.items` 为完整有序内容，与旧 `entry_ids/author_notes` 互斥；保留项的身份、私密备注及学习 membership 不变。自定义私密备注更新使用 item_id，平台项继续使用 entry_id，二者互斥。编辑快照的 items 是完整序列，entry_ids 只列平台引用，不能用它重建混合词表。
- 老客户端的纯平台读写保持旧响应和幂等摘要。没有能力头时读取自定义内容返回明确 409；旧版 content 写入含自定义项的词表也返回 409，不能悄悄删掉未知项。新版连接旧 API 时自定义创建被拒绝，页面保留输入。用户公开继续统一人工审核，审核快照保存自定义文本和顺序，私密备注不进入审核或公开响应。
- 迁移 `20261018120000` 引入项身份及自定义内容；存在当前自定义项或历史自定义审核快照时 down 拒绝破坏性回退。动态 SQL 无新增编译期 query 宏，不修改 `.sqlx`。

建议先发布后端，再发布支持读取自定义内容的 Admin，最后开放新版 Web 创编。旧 Admin 不能查看自定义审核内容；写入新数据后不能回滚到不支持此模型的后端。这里只记录契约和兼容策略，本批未合并或部署，也未运行旧前端/旧后端二进制组合；兼容证据来自旧请求/响应形状、幂等摘要和拒写集成回归。

## 超管 AI 账本

费用通过新增超管接口 `/api/v1/admin/ai-ledger/costs` 与 `/api/v1/admin/ai-ledger/cost-overview` 获取，不改变既有账本和所有管理员共用的首页响应。分别对应 Agent `/v1/model-costs` 和 `/v1/model-costs/overview`；价格快照、人民币十进制金额、已计价及未知数量均按新 DTO 透传。费用区块只在超管首页挂载。累计/今日/本周/本月为北京时间自然周期，金额必须标为预估，部分未知时标为已知部分。

先显式执行 Agent 迁移 `0004` 并更新服务，再发布 Rust，最后发布 admin。未更新的 Agent 返回缺少端点时，新费用区块显示不可用；其他首页数据和原账本接口继续可用。跨仓主记录为 `tsz-agent/docs/features/model-cost-overview/README.md`，包括计价依据覆盖期与维护要求。

`GET /api/v1/admin/ai-ledger` 只接受当前有效的 `super_admin`，不通过业务权限标签委派。参数 `page`（1–1,000,000）、`page_size`（1–100）、可选 UUID `run_id`；返回 `AiLedgerPage`。后端复用 `VOCABULARY_AGENT_*` 连接读取 Agent `/v1/model-calls`，不连接 Agent 数据库，不向浏览器下发服务凭据、提示词或模型原文。上游缺少端点、超时、响应过大或契约不符时返回脱敏 503，成功响应禁止缓存。

汇总覆盖整个筛选结果，缓存命中率按已知 token 加权，缺失观测和费用为 `null`。主记录位于 `tsz-agent/docs/features/admin-ai-ledger/README.md`。先显式迁移 Agent `0003` 并更新其服务，再更新 Rust，最后开放 admin `/ai-ledger`；本仓无新增数据库迁移，现有 API 响应不变。

## 中文释义单选题：学习任务按需算法出题

跨仓主记录为前端 `docs/features/algorithmic-choice/README.md`。单选工作台、全库预生成、人工审核及 Agent 生成回调已移除；`/admin/question-bank` 与 `/api/internal/agent/v1/requests/{id}` 不再挂载。词库独立发布，学习任务直接使用有效发布词义，不读写题库表。历史题库、审核及学习快照保留；退役迁移取消未完成的本地生成并停用旧题，仍在运行的远端 Agent 任务须先完成或取消。

Web 先读取 `/me/learning-capabilities`，旧后端返回 404 时保留拼写。客户端为学习计划和批次请求携带 `X-TSZ-Learning-Capabilities: choice-v1`，计划创建/预览传 `question_type: choice_zh_to_en`；省略题型仍为拼写。旧客户端列表不显示单选，直接打开单选计划或批次得到 409；拼写响应不增加字段。

计划预览按用户当前等级/档位计算可成题单元，计划保存时只冻结目标。首次打开当前批次时，在同一事务按已发布词库生成四个选项、打乱顺序、赋予不透明 ID，并保存答题快照；恢复与重试使用已保存结果，不再次抽题。干扰项现在依赖本地导入 Kaikki 词典的词义与关系证据，先对应当前词性/中文释义，再从具体共同上位概念、明确同类或反义关系召回；不再以近拼写作为兜底。目标和候选的全部已知词义/词性参与同义、共同别名、词形变体、直接上下位关系、完整中文译义和英文等价释义排除，双向已发布同义关系及发布中文其他释义也继续检查。缺证据、无法对应的多义词或合格候选不足三个时不可出题；预览到开练间候选失效则明确拒绝，不静默降题量。没有 AI 调用或人工审核。严格门槛会减少稀疏词典数据的覆盖，也不能证明词典未收录的全部语义。

单选响应的 `options` 仅提供固定随机 ID 和词形，提交 `answer` 为选项 ID；答前不返回正确项、来源或解析。判分仅使用保存的快照，发布来源失效会阻止未作答题继续提交；历史作答与完成事实保留，内容和反馈展示仍受既有来源权限约束。旧版完整学习快照无需题库记录仍可回读。单选不写拼写记忆，和拼写共用同词义去重的每日奖励结算。

`VOCABULARY_AGENT_*` 仅继续服务模型账号连接和历史调用账本，单选出题无需 Agent 配置。发布应先更新前端移除旧入口，再更新后端；旧 Admin 对新后端的题库请求返回 404。新建按需学习轮次后，不可直接回退不支持该快照的旧后端。`lexicon.entries.teaching_eligible=false` 仍排除非教学词条。

派生证据 `dictionary.choice_semantics` 仅覆盖已发布学习词形，由正文导入/更新与发布/激活触发维护，来源继续追溯到原始数据集和 `entry_contents`。请求只读 active 数据集，按完整候选身份每页最多 64 行，共享语义范围页面、发布内容及解析后证据缓存。优先明确关系，再按共同上位概念强度、等级接近度及词长排序；以 24 个合格的不同词条作为比较窗口；窗口不足或未能组成合法三项时继续翻页至穷尽，最终至少需要三个。不会截断已知词义后假定证据完整，超过支持范围直接拒绝该证据。迁移 down 仅删除派生索引/表/触发器，不删除学习事实；现有已保存练习继续按原快照恢复和判分。接口与 Learning wire 不变，前端无需同步发布，但算法启用前需完成新迁移。

回归命令为 `cargo test --locked --test question_bank_handler` 和 `cargo test --locked --lib question_bank::semantics`。50k 发布候选/1000 目标规模验证单独运行 `cargo test --locked --test question_bank_handler on_demand_scale_50k_candidates_1000_targets -- --ignored --nocapture`；本批性能结果记录在跨仓主记录，不沿用旧近拼写算法的延迟数字。

### 拼写题的笔迹识别

支持 `handwriting-v1` 和 `practice-config-v1` 的客户端在服务已配置时，可从 `/me/learning-capabilities` 的 `practice_features` 读取 `spelling_handwriting_v1`。未收到该标记时，普通拼写继续使用键盘。已有 `handwriting_zh_to_en` 题型及客户端兼容行为保留，新任务继续使用原有拼写或混合题型，不改历史数据。带 `unified-spelling-v1` 的单词表直接练习可在没有同配置的活动拼写任务时续上范围相同、尚可作答的旧手写轮次；旧客户端的复用规则不变。

`POST /me/learning-runs/{id}/questions/{question_id}/handwriting` 复用现有请求/响应，只接受本人活动轮次内当前可答的拼写题。混合轮次以该题答题快照为准，有单选选项的题不能识别。识别只返回候选文本，判分和进度仍由原有作答端点处理。服务端使用[自托管 PaddleOCR](../ops/handwriting-paddleocr/README.md)。跨仓主记录见 Web 的 `docs/features/handwriting-spelling/README.md`。

### 按掌握情况安排练习（mastery-v1）

新客户端在 `X-TSZ-Learning-Capabilities` 同时声明 `choice-v1,mastery-v1`。能力响应在声明 `mastery-v1` 时增加可选 `practice_modes: ["mastery_v1"]`；未声明时保持旧表示，学习响应包含该能力头的 Vary。前端仅在服务端明确支持后，给计划预览/创建发送可选 `practice_mode: "mastery_v1"`；省略继续原覆盖模式。新模式适用于拼写和单选，既有任务及历史批次保持原规则。

新计划 `mode=mastery_v1`，可选 `mastery` 提供未学词义、待巩固、跨天确认、到期数量及下一复习日；`current_cycle` 的覆盖数在该模式表示跨天确认数，和单次有效作答完成分开。`LearningRun.practice_mode` 仅在新模式出现；`LearningQuestion.practice_kind` 对复习/重练分别为 `review|retry`，新学省略。旧客户端列表隐藏新模式，直接读取/写入返回 409。`mastery_v1` 不开放固定整轮的下一轮/重置操作，持续按到期和未学内容安排小批次。

每次初始队列最多 20 题（每日任务可配置 1–20），同一词条仅取一个词义；优先到期复习，再选未学目标。错误或 `answer: "不确定"` 会追加独立题目/作答事实，至少隔三道其他题且总量不超过 30；不足间隔或达到总量上限留待下个学习日，不追加填充题。新模式按服务端顺序答题，来源失效不能通过跳题缩短重练间隔。重练单选的选项顺序与不透明 ID 重新固定，刷新继续使用同一快照，既有错误事实保留。奖励仍按已完成批次的不同词义去重，同日重练不推进拼写记忆，单选始终不写拼写记忆。

掌握状态按任务内词条/词性/词义保存，拼写与单选分开。首次正确仅记熟悉，同日重复正确不能跨天确认；跨学习日再次正确后依次按 3、7、14、30 天复习，任意错误重置确认并次日复习。沿用北京时间 04:00 的服务端学习日。每日任务一天一个批次；长期任务完成后可继续未学目标，已经练过的词义当天不会通过另开批次重复确认。统计明确以词义为单位，不把多义词数量混成新词数。

配套发布需先升级兼容后端，再开放带能力探测的新前端。新前端访问旧后端不发送新模式字段，保留旧任务行为；新后端保留旧表示和旧学习事实。迁移 `20261030050000` 增加独立重练/掌握状态并保留首次作答约束，空数据 up/down 已验证；存在新模式事实后 down 明确拒绝，不能删除练习事实来强行回退。按需干扰项质量优化本身不改 wire；本节的新增模式需要同步后的客户端契约。

### 掌握模式来源更新

掌握任务在原有 cycle preview/confirm 协议增加 `operation: refresh_sources`。预览响应仅此操作增加可选 `source_refresh`，返回 `refreshed_count`、`changed_content_count`、`unavailable_count`；旧操作的响应继续省略该字段。客户端须先展示更新范围与影响，再以预览指纹、任务版本和请求键确认。确认返回原 cycle ID，保留原单元及首次作答关联，不建立新轮次。

重新投影只使用当前有效权限与当前发布内容，不借用进行中批次的删除宽限。仅匹配原任务中的同一词条/词性/词义，不添加新目标，不删除仍不可用的单元。内容未变时保留掌握进度及复习日期，题面或有效答案改变时仅重置对应确认状态；历史题目/答案快照不改写，历史内容展示继续受既有来源权限约束。旧活跃批次取消，下一次开练按当前合法候选重新物化固定选项。

预览指纹同时绑定旧单元/调度状态和新来源；中途作答、重新发布或其他恢复会要求重新预览。更新单元、取消旧批次和幂等回执在同一事务提交，回执重放不重复更新来源或取消新的批次。迁移 `20261030060000` 仅扩展操作约束；空数据 down/up 与已有来源更新回执后的回退拒绝均已验证。配套先升级后端再开放新入口，旧覆盖/重建操作保持原行为。

## 词表全来源练习与拼写回退（2026-10-30）

跨仓主记录在 tsz `docs/features/wordlist-practice/design.md`。已授权访问的词表（包括自己的非公开词表）和有效自定义词可参与计划出题；权限、学习设置及任务配额保持原约束。单选没有可靠干扰项时按题使用拼写，不制造低质量选项。

- 当前 Web 学习请求声明 `X-TSZ-Learning-Capabilities: choice-v1,mastery-v1,wordlist-spelling-v1`。`mastery-v1` 仍只控制新掌握模式；新客户端可继续读取既有覆盖/历史任务。未声明拼写回退能力的旧客户端访问混合单选任务或创建相关新轮次时明确返回 409，提示更新。
- `LearningQuestion.options` 仍为原有可省略字段，客户端按每题是否有选项决定控件、提交校验与历史答案展示，不按批次题型强制整批单选。端点及 JSON DTO 形状相对当前主线保持不变。
- 自定义题在内部以词表范围内的真实 item_id 和 membership 标识，不冒充平台 entry/POS/meaning。保存的词面及释义快照用于来源变更校验；有效空白先规范化，不能形成答案的项计入 `no_base_form`，不使其它来源整体失败。自定义项支持计划内掌握状态、有界重练和来源重新确认，不写平台词义记忆。
- 重新确认来源仅更新当前目标的来源与必要掌握状态，历史 questions/answers 不改写。旧生成版本的轮次采用新投影后，版本同时更新，保证后续混合题仍受能力协商保护。
- 迁移 `20261030070000` 增加内部自定义题身份并放宽平台专属列的非空约束，以互斥约束保证来源正确。存在自定义题或 `wordlist_all_v1` / `wordlist_mixed_v1` 轮次/批次时 down 拒绝回退；不能直接运行不支持这些判分快照的旧二进制。历史平台数据的往返迁移和继续判分已有回归。

建议先升级兼容 Web，再升级 API；新客户端的额外能力标记由旧后端按逗号拆分处理。整合后的候选两端已在独占本地环境复验；没有执行旧二进制的完整混合部署验收，也没有合并或部署。

### 词形默认模版（TASK#160）

主记录见前端仓库 `docs/features/task-160-default-form-template/README.md`。词形配置与目录新增 `is_default`；新建省略时开启，修改省略时保留当前值，原形禁止关闭。`allowed_form_types` 继续列出全部可添加类型，`default_form_types` 仅列出开启项，顺序沿用词形排序。前端仅在新建词条/新增词性时铺默认模版，不删除历史内容。

迁移 `20261102020000` 为历史词形默认开启，down 会丢失开关设置但保留词形。旧客户端请求可继续使用；旧前端仍自动铺全部可用项。新前端遇旧 API 禁用开关，建议后端先更新，再更新前端。本地实施与隔离联调已完成，前后端关联 PR 记录提交、审查与 CI 状态；未执行合并或部署。

## 界面语言目录与偏好（第二批）

主记录：前端仓库 `docs/features/internationalization/README.md` 与 `phase-2-contract.md`。
`GET /api/v1/i18n/capabilities?surface=web|admin` 公开返回各端语言目录，默认仅 `zh-Hans`。
`GET/PATCH /api/v1/me/preferences` 保存本人可空 `interface_locale`，免手机号绑定或学习引导；
后台复用 profile/preferences，`dialect` 与 `interface_locale` 按字段原子更新，后者 null 为清除。
旧客户端仍可只写 dialect，新客户端遇到旧 API 目录 404/405 时关闭新增写入。
错误文案语言、目标语、媒介语、语音及学习设置均不变。

迁移 `20261108010000_interface_preferences` 为 users/admins 添加可空列，已有偏好时 down 拒绝丢数据。
注意 SQLx 严格启动校验：旧二进制会因未知迁移账本拒绝启动，不能通过保留新增列直接回退旧 main。
发布前须准备理解此迁移的兼容回退版本；本批未放宽通用迁移校验，也未部署。

## 新词库语言基础（本地配套，2026-11-11）

`/api/v1/admin/lexicon-next` 仅提供 capabilities、创建、读取、整份草稿保存和语言视图；目标语 en（en-GB/en-US），媒介语 zh-Hans/zh-Hant。权限沿用 words.access/create/edit/edit_others，保存使用 expected_revision，目标语言不可原地修改。generation/publishing 均为 false；没有审核、发布、公开读取、AI 或音频端点。

新增 `20261111090000_lexicon_next` up/down；down 会删除全部新库草稿和历史，旧库不变。前端通过能力目录关闭旧后端上的新入口，不回退 V3。唯一主记录位于前端 `docs/features/smart-lexicon-reconstruction/{requirements,design,evidence}.md`；本次只本地提交，不代表已部署或线上混合版本验收通过。

## 新词库创建检测参考（本地完成，2026-11-11）

主记录见前端 `docs/features/smart-lexicon-reconstruction/evidence.md` 第 10 节。新增 `POST /api/v1/admin/lexicon-next/detections`，请求 `target_language`、`surface`，响应 `surface`、`kind` 与平级 `matches`；要求 `words.access` 和 `words.create`。每条来源记录独立返回，不选择主词、不预填或写入草稿。仅查询 active 词典内容及直接关联拼写；关联目标使用 PostgreSQL 16/18 均具备的 ICU root 规则预筛，再由统一 Rust 归一化判定。词典不可用返回 503，无匹配返回空数组。创建接口和既有响应不变，无迁移；OpenAPI 已原生导出并由前端同步，配套发布应先 API 后 Admin。本批完成隔离路由、数据库与浏览器联调；配套交付与部署状态续记于 PR #397 及其验收回执。

## 新词库已有词条检测（2026-11-12）

前端主记录：`docs/features/smart-lexicon-reconstruction/evidence.md` 第 11 节。新增 `POST /api/v1/admin/lexicon-next/entry-matches`，输入 `target_language/surface` 及可选 `page/page_size`，返回回显、已有管理列表摘要和分页。要求 `words.access/create`；当前词形匹配，无词形草稿回退词头，包含垃圾桶，跨类型多词词形可命中，同条去重。默认 20、上限 100、1 基；count/rows 同一个只读快照，页码超过当前结果时回落到有效末页。旧 `/detections` 响应与创建/保存格式保持不变，无迁移；新增端点先发布 API，再发布 Admin。

## TASK#190：逐侧配音协议 v6

- `X-TSZ-Voice-Versions: v5` 仍指 #401 的旧整份多选推荐模型；逐侧 `dubbing.uk/us`、`recommendations` 数组、发音 `source` 与保存侧 `accent` 使用 `v6`。旧版本读取会移除其无法理解的逐侧元数据，新内容及保留的旧模型内容均保护旧客户端写入，不以 v5 表示支持逐侧格式。
- 每侧 `{mode, recommendations?}`。来源数组最多 2000 项、不可为 null，来源身份 `(group_id, recommendation_id)` 在本侧唯一；不同来源可共享同一去重音色和 `contribution_id`，不得重复增加播放概率。显式来源数组仅用于 local，空／省略来源仍可独立配置；inherit 不携带固定推荐来源。目录按侧单选由客户端交互保证，服务器继续保留有序多声池及取消缓存的既有容量和校验。
- 旧存储全局 inherit/local 只在读取副本映射为两侧相同模式，声音、版本、参数及资产不变，不执行全库迁移。原始整份元数据保留为 `VoiceProfileV3.legacy_dubbing`，不伪造无法无损对应的推荐身份。合法保存时服务端按稳定属主保留未回传的原出处，禁止改写或伪造；同一聚合内的重排、区域拆分和配置复制可保留已有可信出处。新活动 dubbing 不恢复根 mode 或 pair_id。
- 分组协议独立协商：`X-TSZ-Dubbing-Groups: v4` 返回直接 uk/us 列表和 order_revision，所有分组写入需 v4；旧 v3 读取只返回 `recommendations:{format:legacy,uk,us}`，不制造等长配对。旧写入在解码配对正文前返回升级冲突；v2 和未协商的旧只读表示继续保留。
- 本任务新增 `20261112090000_dubbing_side_dependencies`；up 只给已有依赖加双侧默认值，后续保存精确登记继承侧。down 在存在单侧依赖时拒绝有损回退；新逐侧写入也不能假定旧二进制可读，发布必须依据实际基线的隔离演练及批准恢复策略。后端先提供兼容只读及旧写保护，再启用配套 v6 客户端的新写入；完整新旧组合仍以配套验证回执为准。

TASK#190 与后续 #402 的耦合：录音 `is_default` 保留 absent／true／false 三态；显式取消不得变回旧 fallback。无显式 v6 source 的旧数据继续采用 #402 的录音优先与取消规则；v6 显式 IPA／UPS／spelling／none 不被其他源的缓存录音覆盖。upload 活动源若本侧已明确取消全部录音，保存／发布拒绝空池，不改选别的取消缓存；未设置选用状态的旧数据保留兼容初值。

## 语体色彩与行业领域配置

新增独立管理目录 API：`/api/v1/admin/lexicon/taxonomies/{kind}`，类别为 `registers` / `domains`；GET 分页搜索、POST 新建、PATCH `/{id}` 修改、DELETE `/{id}?base_revision=` 删除。修改也须发送 `base_revision`。读取沿用 `lexicon_settings.access`，新增/编辑使用 `lexicon_settings.edit_taxonomies`，删除沿用 `lexicon_settings.delete`；写入会在事务内重新核实授权。

迁移 `20261113150000_lexicon_taxonomies` 仅新增目录表，尚未接入词条/译词/例句引用。配套前端任务主记录见 tsz 仓库 `docs/features/lexicon-taxonomies/README.md`，包含范围、错误契约、兼容顺序、验证与清理；不在此重复维护任务状态。

### 新词库语法配音

主记录在前端 `tsz` 仓库 `docs/features/lexicon-next-grammar-dubbing/README.md`。语法变体新增可选 `voice_profile`、`audio_assets`，复用现有音频生成、上传、资产所有权及引用保护，通过草稿 JSONB 持久化，无数据库迁移。

客户端同时协商 `x-tsz-next-grammar: v1` 与 `x-tsz-next-grammar-audio: v1`，能力目录才返回 `grammar_audio: true` 并输出配音字段。旧客户端读取省略新增字段，旧写入按稳定变体 ID 保留已有配音；正文改变时清除旧音频引用。先发布后端再发布前端；已有配音数据后不能回退到不认识这些字段的后端。此任务不扩展新词库发布或后台自动更新队列。

### 新词库语法结构细分词性

主记录见 `tsz` 仓库 `docs/features/zentao-317/plan.md`。能力、词条、语言视图和发布接口同时收到 `x-tsz-next-grammar: v1` 和 `x-tsz-next-grammar-multi-sub-pos: v1` 后，能力目录返回 `grammar_multi_sub_pos: true`，结构按 `sub_pos_codes` 数组返回。写入可继续使用旧标量 `sub_pos`，同一行只能提交一种表示。词义和 AI 推荐仍使用单值。未协商时只能处理零个或一个标签，遇到多标签返回 HTTP 422 并提示升级。

草稿和发布快照沿用 JSONB。空集合省略字段，单标签保存标量，多个标签保存数组。写入多标签后，回退版本也必须支持数组。

## 新词库词义总体数据

主记录与验收位于前端 `tsz/docs/features/lexicon-sense-metadata/README.md`。`NextMeaning` 和语言视图增加可选、非 null 的 `level`、`frequency`（十进制字符串）、`depends_on_context`，通过现有草稿 JSONB 保存，无迁移；等级及 0–100 / 最多两位小数的词频规则复用 V1 校验。

协商 `x-tsz-next-meaning-metadata: v1` 后能力目录返回 `meaning_metadata: true`。旧客户端响应省略扩展，旧写入按稳定词义 ID 保留已保存总体数据；新客户端可清空词频。等级筛选使用当前保存版本。先发后端再发前端；出现新字段草稿后不可直接回退到不认识这些字段的旧后端二进制。AI 生成和审核不在本轮范围。

### 新版词库：媒介语译词元数据

配套主记录：前端 `docs/features/lexicon-medium-equivalents/README.md`。首批仅手工编辑，不开放 AI 生成或审核。

- `x-tsz-next-equivalents: v1` 协商后，capabilities 返回 `equivalent_metadata: true`；译词可带 `metadata: { register_ids, domain_ids, commonness }`。未协商读取省略扩展，保存按稳定译词 ID 保留隐藏元数据；已有译词不能改媒介语。
- 独立评分为 `{ domain_id?, score, assessed_at? }`，省略 `domain_id` 表示通用维度。通用和领域 `score` 均为 0.1–100、最多一位小数的十进制字符串。`"100"` 和 `"100.0"` 均返回 `"100.0"`。服务端维护 `assessed_at`，分值不变时保留原评估时间，继承分不存储。AI 建议的 `commonness` 使用同范围和精度的 JSON 数值。先升级 Rust 及共享客户端与后台，再允许 Agent 输出满分。写入满分后，旧版保存校验会拒绝这些草稿。
- `NextMeaning.no_equivalents` 为明确无译词的媒介语列表；同语言不可同时有译词。语言 view 返回当前媒介语的布尔值，并据此区分缺项。
- `GET /api/v1/admin/lexicon-next/equivalent-catalog` 需要 words.access，一次返回完整 registers/domains 两类选项，无配置管理权限的词库用户可读取，目录管理权限不变。
- 新迁移 `20261115100000` 增加当前元数据投影和按保留 revision 的真实目录引用。被当前/历史引用的目录删除返回 409 taxonomy_conflict；永久删除词条后引用随 revision 清理。保存与目录删除由行锁及外键保护。
- 先发布后端再发布前端；已产生扩展快照后 down 明确拒绝，需要兼容的数据回退方案，不能直接运行拒绝未知字段的旧二进制。

## 2026-11-15：新版例句人工维度与预览

任务主记录在 tsz `docs/features/lexicon-step3-sentences/README.md` 的人工录入与预览扩展章节。

`x-tsz-next-sentence-details: v1` 协商 `sentence_details` 能力及例句资源的 `metadata`。原文变体包含语体/领域 UUID 和人工来源；译文包含可空的自由度及人工来源。自由度 0–100、精度 0.1，由后端派生已有 style；未评估时不伪造分数，旧资源 style 保留。来源区分引用、改写、AI 与人工原创，外部来源只登记、不视为核验通过。

独立例句 GET/POST/PUT 按请求头返回表示并设置 Vary。旧客户端不收到扩展字段，修改当前目标变体或媒介语言中已有扩展的内容时 422 拒绝并提示刷新；新客户端漏掉已有扩展字段同样拒绝。其他目标语/媒介语继续按现有范围完整保留。配置引用在保存事务内加锁并由外键保护。新增迁移 down 在含扩展数据时拒绝，回退后端需另定无损方案；可回退前端并保留新后端。

新版前端遇旧服务只开放基础例句；过渡组合须先上线新后端，再开放扩展编辑。审核发布、AI 生成及公开 reader 不属于本批。

### 新版词库：词义方言配对（#177）

协商 `x-tsz-next-dialect-pairs: v1`：能力目录返回 `dialect_pairs`，读取和保存草稿、语言视图以及当前已发布状态可返回 `dialect_meanings`。完整草稿 PUT 的可选 `dialect_changes` 与词条一起提交；修改涉及的每个对方均须具备编辑权限并匹配版本。已配词义的旧目标版本使用 `previous_target_revision`，新目标使用 `target.revision`。两端发布顺序不限，发布状态的 `paired: true, target: null` 表示本侧已记录配对但当前无可用的双向发布链接，不得用草稿补全。兼容顺序、回退限制与验收见前端主记录 `docs/features/lexicon-next-dialect-pairs/README.md`。

## TASK#232 词形出题资格与双题源

跨仓主记录见前端仓库 `docs/features/zentao-232-form-eligibility/README.md`。目录字段 `default_question_eligible` 只初始化新增词形。新版词条和发布读写使用 `x-tsz-next-form-questions: v1`，以具体词形 ID 保存设置，旧客户端省略时保留既有值。

学生词表同时读取旧库与新版当前发布。发布和恢复时自动准备学生用的内容与索引，启动时补齐已有发布。归档移出题源，词形出题开关继续随发布版本生效。候选搜索和批量导入携带 `X-TSZ-Wordlist-Source: v1` 时返回可选的 `source_library`。

旧 Admin 仍可通过 `GET /api/v1/admin/lexicon-next/entries/{id}/assessment` 读取兼容状态。保留原 `PUT` 的权限与响应结构；与当前状态完全一致的通过请求可重放，尝试撤销或使用过期版本时返回 409。历史决定留作原始记录。

### 智能词库词形发布配音

词形编辑试读使用 `POST /api/v1/admin/speech/previews`。草稿保存音色、来源和用户上传的录音。正式合成由 `POST /api/v1/admin/lexicon-next/entries/{id}/publication-preview` 发起，客户端同时提交 `base_revision` 和 `base_lifecycle_revision`。主动检查及手动重试发送 `poll_only: false`，刷新恢复和进度查询发送 `poll_only: true`。未传该字段的既有检查请求仍可用。专属测试词条沿用草稿的 `X-TSZ-Test-Run`。

`form_audio_preparing` 表示服务端仍在准备，`form_audio_failed` 提供失败读法和原因，`form_audio_unprepared` 表示该版本尚无有效准备结果。三者均返回 `can_publish: false`。当 `can_publish` 为真，使用本次返回的 `preview_token` 确认发布。词条、发布修订或配音依赖发生变化时需重新检查。发布快照持有本次准备的资产，草稿修订独立于准备进度。

## 逐条词形问答（本地配套）

`POST /api/v1/admin/lexicon-next/entries/{id}/generation/assistant` 要求 `words.access`、`words.edit` 和词条归属权限。Rust 调用 Agent 前后均校验权限、归档状态和草稿版本。沿用原候选查询的 `generation` 输入，仅接受 `sections: ["forms"]`，不强制刷新。提交候选的 `source_run_id`、本次 `request_id`、本地 `candidate_revision`、`target`、`current`、`question` 和最近至多六条 `history`。按词性和词形类型定位，限定单字段时需同时给出地区和字段。

Rust 重建候选上下文并调用 Agent 的 `POST /v2/lexicon/form-assistant`，由 Agent 校验来源、处理请求幂等和计费。响应必须匹配请求 ID 和候选版本，只有 `proposal` 可带非空差异。每项仅允许修改本行指定范围内的拼写或字典音标，旧值须匹配。Admin 核对本地版本和行后供编辑选择采纳。问答接口不写草稿，不保存会话。

候选或版本变化、请求 ID 冲突返回 409，输入非法返回 422。每个编辑账号每 10 分钟最多提问 12 次，与词典刷新独立计数，限流返回 429。服务不可用、结果未知或返回不合法时返回 503，不自动重发。该路由无数据库迁移，先更新 Agent，再更新 Rust 和 Admin。旧客户端不受影响。新 Admin 遇旧 Rust 的 404 或旧 Agent 经 Rust 返回的 503 时，仍可手动核对和修改候选。

## 例句候选和逐句问答

主记录见 Admin 仓库 `docs/features/example-candidate-review/plan.md`。查询 `GET /api/v1/admin/lexicon-next/capabilities` 时，携带 `x-tsz-next-generation: v1` 和 `x-tsz-next-example-review: v1` 读取 `example_review`。旧客户端省略后一个请求头时，响应省略该字段。字段缺失或为 `false` 时保留基础核对，不发送生成偏好或逐句提问。

生成和候选查询可在 `NextAgentInput` 中传入 `example_options`。仅限 `sections: ["examples"]`、单个词义且 `examples` 为空数组。对象内五个字段均必填，`count` 为 1 到 12，`levels` 为不重复的 CEFR 等级数组，空数组表示自动选择，`scene` 和 `requirements` 各最多 500 个字符，`translate` 决定是否生成媒介语译文。Rust 将原偏好传入 `scope.example_options`，生成、回读和提问须使用相同偏好。未传时保留原范围。译文的 `proposals.translations[].example` 指向 `proposals.examples` 的原始零基下标。

`POST /api/v1/admin/lexicon-next/entries/{id}/generation/example-assistant` 需要 `x-tsz-next-section-candidates: v1`、词条编辑及归属权限和 `sentences.access`。使用原单词义输入作为 `generation`，禁止强制刷新。传入候选查询返回的 `source_run_id`、原始下标 `target.index`、编辑副本 `current` 以及与词形问答相同的请求编号、版本、提问和历史。副本的 `text` 和 `translation` 最多各 500 个字符，无译文传空字符串，`level` 为 CEFR 等级。

Rust 重建当前上下文后调用 Agent 的 `POST /v2/lexicon/example-assistant`。仅 `proposal` 允许并要求非空变更，`field` 限 `text`、`level`、`translation` 且不得重复。每项 `before` 必须与副本一致，`after` 必须非空且有变化。词形和逐句问答共用编辑者提问限额、响应类型和错误处理。来源失效返回 409，结果未知返回 503，均不自动重试。问答不修改草稿。先更新 Agent，再更新 Rust 和 Admin，无数据库迁移。

## 学生打卡记录

主记录见 Web 仓库 `docs/features/student-check-ins/README.md`。新增 `GET /api/v1/me/check-ins?month=YYYY-MM` 和 `GET /api/v1/me/check-ins/{date}`，仅查询本人。月份省略时取北京时间 04:00 划分的当前学习月。按 `business_day` 和 `next_day_at` 刷新，`rest` 显示 100%，不增减连续天数。按题量合计，不涉及奖励。

迁移 `20261218100000` 保存每日任务和进度。旧版任务在服务启动时按现有出题资格补齐，启用前不追算历史。旧服务缺少查询路径，先升级 API 再开放 Web。已有打卡记录时拒绝破坏性 down。

### C 端词典联想

已登录用户可用 `GET /api/v1/dictionary/suggest?q=…` 查询 2–100 字符的英文前缀。返回 `items`，最多 6 条，每项含 `entry_id`、`term`、`pos`、`gloss`、`correction`。只读当前已发布数据，选择后仍须按词面重新查询。旧服务缺少接口时 Web 保留本地历史和提交查词。跨仓记录见 tsz 的 `docs/features/dictionary-autocomplete/README.md`。

## 个人考点练习 skill_v1

个人词表直练、每日与长期任务支持单选、原形拼写及其组合。发布前需迁移 `20261218233100_skill_practice`。`LEARNING_SKILLS_ENABLED` 默认关闭，开启后客户端将 `skill-practice-v1` 加入原学习能力头，在 `GET /api/v1/me/learning-capabilities` 的 `practice_modes` 包含 `skill_v1` 时才允许新建。关闭开关保留存量练习访问。旧客户端读取旧任务，禁止重新解释已发题。

- 创建和预览传 `practice_mode=skill_v1` 以及 `skill_config`。`entry` 为 `plan` 或单份长期直练 `wordlist`，`question_types` 取 `single_choice`、`spelling` 的非空不重复子集。省略旧题型开关。沿用预览指纹、幂等键、权限校验和题面快照。
- 主练完成后按需请求 `POST /api/v1/me/learning-runs/{id}/remedies/next`，以幂等键领取或恢复。`ready` 返回题面，`cooldown` 可以稍后重试，`finished` 表示当前无需补练。通过 `POST /api/v1/me/learning-runs/{id}/remedies/{remedy_id}/answers` 提交。已答请求回放为 `answered`。补练不改主练总量、首答、奖励和打卡。
- 词表学习数据按能力头返回单项 `skill_status`。同一考点的辨义与主动拼写分别确认。材料频率无法跨词比较时保留中性排序。私有练习仍需原授权。已有新模式数据时数据库拒绝有损回退。
- 前端主记录位于 `tsz/docs/features/practice-by-skill/plan.md`，当前只涉及阶段 0 至 5。旧模式及班级协议继续沿用原有规则。

## 个人听写

在已有 skill-practice-v1、skill-text-v1 和 practice-config-v1 基础上追加 dictation-v1。仅在学习能力返回 practice_features 包含 dictation_v1 时新建。使用个人计划现有的预览、创建及开始轮次接口，传 practice_mode=skill_v1 和 skill_config，其中 entry 为 plan 或 wordlist，question_types 仅含 dictation。不能组合其他题型。保留底层 form_spelling_zh_to_en 存储兼容，展示以计划 question_types 和逐题 skill_kind 为准。词表进度用独立的 dictation 类型。没有该能力的旧端不展示相应计划，直接访问返回 409。

题面 prompt.definition 以四个下划线表示唯一空位。GET /api/v1/me/learning-runs/{id}/questions/{question_id}/audio 使用冻结口音 uk 或 us，返回 dictation_v1 与正式录音短期签名。错口音或失效材料不返回音频，未来未答题不可提前播放。浏览器在播放启动后解锁作答。后端确认已签发取音授权，未取音提交返回 409。重播不计拼写提示。原有文本答题接口只提交空位答案，补练使用原题 ID 请求录音，提交仍使用 remedy_id。首答和补练分开记录。

本地验收及主记录见 tsz 的 docs/features/practice-by-skill/plan.md 第 7.1 阶段。新环境先应用 20261220090000、20261220090100、20261220090200 三项迁移并更新 API。受控清单通过 psql -X -v ON_ERROR_STOP=1 -f ops/import-dictation.sql < approved.csv 在目标库事务导入。无表头 CSV 按 publication_id、meaning_id（沿用原数据库列）、sentence_id、accent、min_level、sentence、answer、asset_id 排列。只导入已核验的当前发布和正式录音，拒绝过期引用，重复导入不重开已停用材料。换版需要重新核验。确认 LEARNING_SKILLS_ENABLED 和正式音频存储配置后再开放 Web。停用材料会阻止相关题目继续使用。存在听写任务、播放证据或材料时相应降级迁移会拒绝执行。已有听写数据时保留具备新协议的后端。
