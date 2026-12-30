# 父子 Issue 与阻塞依赖

> 状态（0.12.0）：已实现。接口与命令仅处理同仓库 Issue，使用仓库内编号。

## 关系语义

一个 Issue 最多有一个直接父项，可以有多个子项。设置新的父项会替换旧关系。阻塞依赖独立于父子关系，允许一个 Issue 有多个阻塞项，也允许它阻塞多个 Issue。两张图各自禁止自引用与环。

例如，先执行 `ifg issue relation set-parent 12 3`，再执行 `ifg issue relation add-dependency 12 7`。查询 #12 时，父项为 #3，阻塞项为 #7。查询 #3 可看到子项 #12，查询 #7 可看到它阻塞 #12。闭合 Issue 不会删除关系，也不会自动改变其他 Issue 的状态。调用方可以根据引用的 `state` 区分已关闭的阻塞项。

## REST API

路径前缀为 `/api/v1/repos/{owner}/{name}/issues/{number}`。

| 方法与相对路径 | 请求体 | 行为 |
|---|---|---|
| GET /relations | 无 | 查询直接关系 |
| PUT /parent | `{"parent":3}` | 设置或更换父项 |
| DELETE /parent | 无 | 清除父项 |
| POST /dependencies | `{"depends_on":7}` | 添加阻塞当前 Issue 的项 |
| DELETE /dependencies/{issue_number} | 无 | 解除指定阻塞关系 |

成功统一返回 200。响应包含 `parent`（无父项时为 null）、`children`、`blocks`、`blocked_by` 和当前 Issue 的 `updated_at`。列表按编号升序，每条引用仅含 `number`、`title`、`state`、`repo_id`。写入可携带查询参数 `expected_updated_at`（读到的 RFC 3339 时间戳），以及 `Idempotency-Key` 请求头。版本只保护当前 Issue 的更新，关联端发生变化时请重新查询。

查询要求仓库可读，修改要求写权限。归档后关系接口返回 403。缺失、软删除或仅存在于其他仓库的编号返回 404。自引用返回 400，形成环返回 409 `ISSUE_RELATION_CYCLE`，版本冲突返回 409 `VERSION_CONFLICT`。存在任何入边或出边时，跨仓转移返回 409 `ISSUE_TRANSFER_BLOCKED`，须先解除关系。

## 数据与并发

- 新迁移 `m20261222_000002_issue_relations` 建立 `issue_relations` 与 `issue_dependencies`。前者以子项 ID 唯一，删除行即清除父项。后者以被阻塞项和阻塞项 ID 组合唯一。均含仓库 ID、操作者、创建时间、反向索引与仓库和两端 Issue 外键。原有 Issue 初始均无关联，回退旧程序时保留数据。
- 关系修改在读取图之前锁定源仓库。转移按仓库 ID 升序锁住两端，再分配目标编号并迁移条目。PostgreSQL 与 MySQL 锁定仓库行，SQLite 先取得写锁。添加边之前从目标迭代检查可达性，即使并发新增的两条边没有共同端点，也不能共同成环。
- 更新以当前 Issue 的 `updated_at` 做条件写入。关系、审计和 `issue.updated` 事件同事务提交，提交后投递 webhook。相同设置及重复解除成功但不会重复写入事件。
- 回归用例在 `crates/rg-http/tests/issue_relations_tests.rs`，默认使用临时 SQLite，可通过 `IRONFORGE_TEST_DATABASE_URL` 选择全新的 PostgreSQL 或 MySQL 测试库。

## 历史编号与转移

`issue_number_claims` 以 `(repo_id, number)` 保留历史编号。创建和转入在仓库锁内使用现存编号与保留编号的最大值加一。导入保留源编号，已用编号冲突时事务回滚。转移后按稳定 Issue ID 直接查到当前仓库与编号，只有目标仍可见才返回 308，不提供目标时返回 404。历史上绑定过多个对象的编号以 NULL 标记冲突，读写均返回 409（`ISSUE_NUMBER_AMBIGUOUS`）。不自动改写已有引用。参见[升级与审计](../operations.md)。
