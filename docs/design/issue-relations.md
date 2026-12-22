# 父子 Issue 与阻塞依赖设计

> 状态：设计中（待确认） ｜ 版本：0.6.0 ｜ 来源：仓库代码 / `.ai/guardrails.md`

## 结论（当前实现状态）

当前 Issue 模型（`rg-db/src/entities/issue.rs`）没有父子关系或阻塞依赖字段，也没有对应的关联表、REST 路由或 `ifg` 命令。现有 `collab_task_dependencies` 只指向协作任务（`collab_tasks`），不是 Issue 的依赖图，直接复用会混淆任务会话与仓库 Issue 的权限/生命周期语义，因此**本次不落地数据库迁移**。

按 `.ai/guardrails.md`，新增表/迁移属于 🟠 CONFIRM，且批量 DDL 风险高；需要所有者明确确认后才能在后续变更中实施。本次已交付同一协作域内无需迁移的部分（增量标签/负责人、版本保护、评论编辑删除、附件与标签克隆），父子 Issue 与阻塞依赖按下述设计留待确认。

## 设计

### 数据模型（需迁移）

- `issue_relations`：`id`、`repo_id`、`issue_id`、`parent_issue_id`（可空）、`created_by`、`created_at`。约束：同一仓库、不同 issue、单父节点。
- `issue_dependencies`：`id`、`repo_id`、`issue_id`、`depends_on_issue_id`、`created_by`、`created_at`。约束：同仓库、不同 issue、`(issue_id, depends_on_issue_id)` 唯一，写入前检测环。
- 两边都存 `repo_id` 以沿用现有仓库范围查询和授权；跨仓库关系不在首版范围（需要额外 `other_repos` 路由声明与双向权限检查）。

### API

- `GET /repos/{owner}/{name}/issues/{number}/relations` → `{parent, children, blocks, blocked_by}`（原始资源对象，嵌套引用仅含 `number`, `title`, `state`, `repo_id`）。
- `PUT /repos/{owner}/{name}/issues/{number}/parent` body `{parent: number}` / `DELETE …/parent`。
- `POST /repos/{owner}/{name}/issues/{number}/dependencies` body `{depends_on: number}` / `DELETE …/dependencies/{issue_number}`。
- 编辑/删除均要求仓库写权限；读取跟随仓库读权限；归档仓库一律 403；事件写入 `issue.updated` webhook 与审计；响应不携带凭据，可声明 `.open().idem()`。
- 写入采用事务：校验同仓库、非自身、无环（BFS/递归 CTE），并在 `issues.updated_at` 上用 CAS 保护，冲突返回 `409 VERSION_CONFLICT`。

### CLI（ifg）

- `ifg issue relation <number>`、`issue relation set-parent|clear-parent|add-dependency|remove-dependency`。
- 支持 `--json`/`--template` 输出原始响应；删除类需要确认 `--yes`；因一次请求一个写操作，可加入幂等键白名单。

### 阻塞点

1. 需要新增数据库迁移（新增表 + 索引），触发仓库护栏 🟠 CONFIRM；必须由维护者确认目标存储与 SQLite/PostgreSQL/MySQL 兼容性后再实现。
2. 迁移与实体/迁移文件名需要避开现有表与单复数规则（见 `CLAUDE.md` 踩坑 #6）。
3. 权限元数据需要为 4 条新路由补齐 `route_meta.rs` 声明，并同步 OpenAPI 快照与 `ifg` 契约测试；跨仓库阻塞依赖如要支持，还需扩展 `other_repos` 授权。

## 验证（本次未执行）

父子/依赖查询与编辑的集成测试、并发环检测、跨仓库 404、归档拒绝；待迁移获批后与实现同批提交。
