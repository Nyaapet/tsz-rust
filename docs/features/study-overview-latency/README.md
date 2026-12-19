# 学习概览和任务列表提速

目标是同一学生的 20 个活跃计划、9 组词表、3 个失效多选目标下，两个 GET 的冷请求和并行请求各低于 200 ms。沿用 study-overview 契约、业务日、权限、已开练宽限期与全局排序。详情和真正开练仍执行完整检查。

1. 在独立库回放活跃计划及相关题源，先保存基线，比较除 server_time 外的完整 JSON。身份、凭据和作答文本不从测试服复制。
2. Web 在概览未返回时发起列表，首页不发列表，保留换日刷新、404 回退和返回位置。用 LearningTasks.test.tsx 覆盖并发与去重。
3. Rust 只让可续练的最高优先级直练参与推荐，普通计划继续参与全局排序。按周期复用打卡替补分组，未覆盖的情况走原校验。用 learning_runs_handler、question_bank_handler 和 learning_tasks_handler 验证。
4. 对照冷启动、并行 HTTP 和 Web 生产构建结果，核对实际数据回放与真实测试服指标的区别。清理专用实例和数据。实施不含发布。

## 2026-12-19 本地验收

基于 Rust `b53921b8` 和 Web `58c5cef1` 的两个 `codex/study-overview-latency` 工作树。首次验收时未改变接口、迁移或实际开练逻辑。测试服未发布。

- 使用目标账号的活跃学习数据和关联发布题源，在专属 PostgreSQL 16、Redis 上回放。包含 4 个普通计划、16 个直练、690 个学习单元、24 个轮次和 432 道轮次题。登录身份使用本地测试联系方式。未复制线上登录凭据、原始作答文本或整个测试库。词典和无关后台数据未全量复制。
- 原版 debug 首次直连耗时分别为 1481.6 和 250.2 ms，复现 3 个失效目标、2 个替补。该基线用于功能对照，不用于计算相对 release 的加速倍数。
- 使用 `cargo build --locked --release --bin tsz-rust` 和 `pnpm build`，通过本地 Next 代理访问 Rust。重启隔离数据库和 API 后，先经代理再直连，各并发请求 50 轮，每轮两个 GET。保留首次请求，不清操作系统页缓存。200 个响应均为 200，除 `server_time` 外与原版 JSON 一致。概览处理 1 条直练和 4 个普通计划，列表处理 4 个普通计划，未触发实时替补计算。

| 本地链路 | 接口 | 首次 ms | 中位数 ms | P95 ms | 最大 ms |
| --- | --- | ---: | ---: | ---: | ---: |
| Web 代理 | study-overview | 137.6 | 14.2 | 97.8 | 137.6 |
| Web 代理 | study-tasks | 101.9 | 11.25 | 64.7 | 101.9 |
| Rust 直连（已预热） | study-overview | 16.1 | 13.4 | 16.3 | 16.5 |
| Rust 直连（已预热） | study-tasks | 10.9 | 8.65 | 11.0 | 11.2 |

内置浏览器登录后首页仅请求概览。从首页打开「查看全部任务」，两请求并行且各发一次，分别 26.3 和 18.0 ms。刷新页面分别为 25.7 和 16.0 ms。推荐续练、4 条待办和 4 条普通任务均显示，切换个人筛选只请求列表。已退出并移除专用数据和服务。

回归可用 `cargo test --locked --test learning_runs_handler --test learning_tasks_handler`、`cargo test --locked --test question_bank_handler check_in_counts_single_choice_replacements` 和 `pnpm --filter @tsz/web test src/features/task/components/LearningTasks.test.tsx`。在专用库运行，预期无失败。发布后在目标账号的练习页用 Network 复测 `GET /api/v1/me/study-overview` 和 `GET /api/v1/me/study-tasks?source=all&view=current&page=1&page_size=12`，各请求含网络须低于 200 ms。缺失或不适用替补投影时仍执行原实时校验，本次耗时不覆盖这些路径。

## 交付审查修正

[Web #1221](https://github.com/Nyaapet/tsz/pull/1221) 同步至 `09c39dd9` 并补充概览失败时的列表缓存清理。上述浏览器与耗时记录对应首次验收。后端复现了两项边界，等待词条锁期间跨过词表所有者注销截止时间，以及词典停用后列表仍显示 5 题而实时详情仅剩 4 题。现在先等词条锁再复核资格，并在获取题源后验证替补版本。

- 迁移 `20261220110000` 增加独立的 `study_replacement_cache` 派生表。每个周期至多一条记录，包含版本、失效目标和替补分组，不存题目或作答内容。启动时随打卡回填预热活跃每日多选，已有打卡记录不因补缓存而重写。
- 只有候选库、任务、词表版本和失效目标匹配时才复用结果。未命中时两个读取接口可在事务内重算并更新派生表，首次重算可能超过延迟目标。私有练习不使用该缓存。开练仍实时校验。
- 隔离库已运行 `sqlx migrate run`、`sqlx migrate revert`、`sqlx migrate run`。新 API 依赖新增表，旧 API 不引用它。回退代码须遵守部署控制器的迁移限制，测试服自动发布为 forward_only。仅在隔离库验证 down，丢失的缓存可重建，不影响学习记录。
- 建议先发布后端再发布 Web，减少旧 API 同时承担两次实时计算的压力。无接口字段、客户端契约或开关变更。

补充验证发现单选预览的版本计数不会随后台多选审核结果变化。对同一周期，审核通过后仍可能命中审核前的空结果。版本比对现同时覆盖该周期关联发布的审核状态和结果、正式多选证据版本、当前词典导入版本及子词性标签，数据库只保存摘要。历史回退链先移除新增派生表再删除学习周期。

## 测试服第二轮

API `4f308983`、Web `9ec54bee`。目标账号在练习页刷新 10 轮，两个 GET 全部返回 200。概览中位 400.3 ms，最大 447.1 ms，10 次超标。列表中位 288.5 ms，最大 398.9 ms，9 次超标。按最近秩计算，这组样本的 P95 等于最大值。两请求重复计算 4 个普通计划，概览另串行校验 1 个直练。48 单元周期的题源阶段约 140 ms，替补投影已命中。

- 用 `cargo test --locked --test learning_runs_handler study_board` 核对并行请求等待同一词条时只有一批普通计划读取，覆盖换源、所有者截止时间、排序和续练。直练按原顺序选取，与普通计划并行。
- 看板减少完整发布快照读取。用 `cargo test --locked --test question_bank_handler check_in_counts_single_choice_replacements` 对照实时详情，覆盖替补版本失效、重新计算和开练。
- 合并后核对自动部署 SHA。内置浏览器在目标账号练习页按 Network 请求发起至加载完成计时，含首次和刷新，逐条核对状态、缓存和请求 ID，两个接口每次均须低于 200 ms。
