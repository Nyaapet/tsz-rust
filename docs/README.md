# 后端文档

## 开发与对接

- 任务流程、代码布局与隔离测试见[开发规范](../AGENTS.md)、[项目结构](project-structure.md)和[测试指南](testing-guide.md)。
- 查询请求、响应及错误码见 [OpenAPI](openapi.json)和 [API 错误](api-errors.md)。契约生成、实际消费者及 Web/Admin 拆仓后的联调路径见[前后端对接](frontend-integration.md)。
- 变更数据库时查[迁移](../migrations/)及 [SQLx 速查](sqlx-type-mapping-cheatsheet.md)，核对已有数据和回退风险。

## 运行与运维

- 部署条件、运行配置与当前执行入口见[运行与部署](deployment.md)。制品验收、事务状态与恢复见[部署控制器](ci/deployment-controller.md)，已完成演练和首次自动发布记录见[自动部署验收](features/backend-auto-deploy/README.md)。
- 数据保护与依赖维护见 [PostgreSQL 备份与恢复](postgresql-backup-restore.md)和[依赖安全检查](dependency-security.md)。
- 临时资源批次见[配置和隔离](../ops/test-resources/README.md)与[精确清理](test-resource-purge.md)。
- 业务维护入口包括[音频资产](../ops/audio-asset-lifecycle/README.md)、[试听对象](../ops/speech-preview-lifecycle/README.md)、[语音目录](../ops/speech-voice-catalog/README.md)和[词条发布](../ops/lexicon-publish/README.md)。

## 业务参考

| 主题       | 文档                                                                                                                                       |
| ---------- | ------------------------------------------------------------------------------------------------------------------------------------------ |
| 用户与账号 | [用户域](user-domain-reference.md)、[注销](account-deletion-design.md)                                                                     |
| 登录与会话 | [登录](login-design.md)、[Token](auth-token-design.md)、[会话刷新](session-refresh-design.md)、[验证码](otp-design.md)                     |
| 管理端     | [管理域](admin-design.md)、[账号管理架构](admin-account-management-architecture.md)                                                        |
| 词库       | [V3 模型](word-data-model.md)、[词性配置](part-of-speech-config-design.md)、[词库与学习边界](features/lexicon-learning-boundary/design.md) |
| 参考词典   | [轻量词头导入](dictionary-import.md)、[完整正文导入](dictionary-content-import.md)                                                         |
| 语音与发音 | [Azure TTS](azure-tts-provider-design.md)、[TTS 预览](tts-preview-api-design.md)、[IPA/UPS](ipa-ups-integration.md)                        |
| 基础设施   | [Redis](redis-design.md)、[对象存储](object-storage-design.md)                                                                             |

## 方案与验收记录

- [新版智能词库后端优化方案](features/lexicon-next-architecture-assessment/2026-12-13.md)按管理端操作梳理保存、发布、批量归档与助手任务的优化顺序及验收条件。
- [功能方案与验收](features/)保留任务决策和对应版本证据，包括[词库领域重构](features/lexicon-domain-refactor/progress.md)与[词形类型和方言解锁的实施记录](features/form-type-dialect-unlock/design.md#0-实施状态已落地)。
- 定级测试的[产品方案](placement-product-plan.md)和[前端方案](placement-frontend-guide.md)仍待评审，现有 OpenAPI 未提供其中的定级接口。

当前接口和业务行为以所选提交的 OpenAPI 及实现为准，数据库以迁移及实际账本为准。设计稿、验收及共享文档仓的记录按各自版本和环境读取。现场状态查对应环境的部署回执。
