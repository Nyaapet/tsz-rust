# 学习概览和任务列表提速

目标是同一学生的 20 个活跃计划、9 组词表、3 个失效多选目标下，两个 GET 的冷请求和并行请求各低于 200 ms。沿用 study-overview 契约、业务日、权限、已开练宽限期与全局排序。详情和真正开练仍执行完整检查。

1. 在独立库回放活跃计划及相关题源，先保存基线，比较除 server_time 外的完整 JSON。身份、凭据和作答文本不从测试服复制。
2. Web 在概览未返回时发起列表，首页不发列表，保留换日刷新、404 回退和返回位置。用 LearningTasks.test.tsx 覆盖并发与去重。
3. Rust 只让可续练的最高优先级直练参与推荐，普通计划继续参与全局排序。按周期复用打卡替补分组，未覆盖的情况走原校验。用 learning_runs_handler、question_bank_handler 和 learning_tasks_handler 验证。
4. 对照冷启动、并行 HTTP 和 Web 生产构建结果，核对实际数据回放与真实测试服指标的区别。清理专用实例和数据。实施不含发布。

## 2026-12-19 本地验收

基于 Rust `b53921b8` 和 Web `58c5cef1` 的两个 `codex/study-overview-latency` 工作树。未改变接口、迁移或实际开练逻辑。测试服未发布。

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
