# 后端项目结构

## 入口与公共设施

| 位置                                | 职责                                    |
| ----------------------------------- | --------------------------------------- |
| [src/main.rs](../src/main.rs)       | 进程入口、连接依赖、部署迁移子命令分派  |
| [src/lib.rs](../src/lib.rs)         | 模块出口、应用装配、启动迁移与监听      |
| [src/config.rs](../src/config.rs)   | 环境配置与校验                          |
| [src/error.rs](../src/error.rs)     | 业务错误与 HTTP Problem Details         |
| [src/openapi.rs](../src/openapi.rs) | OpenAPI 装配                            |
| [src/api/](../src/api/)             | 公共提取器与分页等 API 支持             |
| [src/platform/](../src/platform/)   | 数据库、Redis、对象存储等基础设施       |
| [src/bin/](../src/bin/)             | 显式运行的一次性工具，包括 OpenAPI 导出 |

## 业务模块

| 位置                                                                                           | 职责                                           |
| ---------------------------------------------------------------------------------------------- | ---------------------------------------------- |
| [src/auth/](../src/auth/)、[src/user/](../src/user/)                                           | 用户认证与用户业务                             |
| [src/session/](../src/session/)、[src/otp/](../src/otp/)                                       | 刷新会话与验证码                               |
| [src/admin/](../src/admin/)                                                                    | 管理端身份、账号、资料与权限                   |
| [src/catalog/](../src/catalog/)                                                                | 词性、词形类型等目录配置                       |
| [src/lexicon/](../src/lexicon/)                                                                | 旧库 V3 的词条、发布、引用、共享例句与音频资产 |
| [src/lexicon_next/](../src/lexicon_next/)                                                      | 新版词库的多语言草稿、独立例句、发布与测评资格 |
| [src/wordlists/](../src/wordlists/)、[src/dictionary/](../src/dictionary/)                     | 学生词表与词典查询                             |
| [src/learning_tasks/](../src/learning_tasks/)、[src/learning_memory/](../src/learning_memory/) | 学习任务、作答判分与个人复习                   |
| [src/speech/](../src/speech/)                                                                  | 语音目录、发音与合成相关能力                   |
| [src/test_resources/](../src/test_resources/)                                                  | 测试批次归属和版本化对象清理                   |

模块按实际大小采用单文件或子目录，不要求所有业务都生成同样的骨架。现有仓储使用具体实现；不能根据历史教程要求补出 trait/fake 双层仓储。

## 配套目录

- [migrations/](../migrations/)：数据库结构演进；部署前核实实际迁移区间与恢复方案。
- [tests/](../tests/)：跨模块、HTTP、数据库等测试；具体方法见[测试指南](testing-guide.md)。
- [.sqlx/](../.sqlx/)：SQLx 离线查询缓存，不能替代测试数据库。
- [ops/](../ops/)：部署、制品验证、导入与运维工具。
- [.github/workflows/](../.github/workflows/)：实际 CI 定义。
- [docs/README.md](README.md) 提供现行文档导航。`features/` 中的设计、进展和验证对应各自任务版本。

开发与交付门禁见 [AGENTS.md](../AGENTS.md)。Web、Admin 与 Agent 所用契约的入口见[前后端对接](frontend-integration.md)。
