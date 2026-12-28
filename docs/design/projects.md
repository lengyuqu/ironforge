# 个人与组织跨仓项目

状态：已实现（MVP，0.11.0） ｜ 可信度：确认 ｜ 来源：`crates/rg-http/src/api/projects.rs`、`crates/rg-core/src/project/`、`crates/rg-db/src/migrations/m20261224_120001_create_projects.rs`

## 目标

同一个项目可以追踪同一实例内多个仓库的 Issue 和 PR，并维护项目内的状态流转。支持以下操作。

- 个人拥有、默认私有的跨仓项目：`create / list / view / edit / close / reopen`。
- 条目：`add / list / edit / remove`，内建状态 `todo`、`in_progress`、`done`。
- 项目操作不需要当前 Git 仓库；添加条目显式给出 `owner/repo`、类型（`issue` / `pr`）与编号。
- 状态只存在项目内，不回写 Issue 或 PR。

组织项目使用稳定的组织 ID。组织所有者与直接管理员管理项目，其他成员按管理者、编辑者或查看者角色访问。条目另受源仓权限约束。支持自定义字段、迭代、草稿转换及结构复制。复制项目结构不复制源条目、成员权限或个人备注。

## 数据模型

迁移 `m20261224_120001_create_projects` 创建项目与条目。后续迁移 `m20261225_000001_issue_transfer_identity` 修复跨仓转移的稳定身份。

### `projects`

| 字段 | 类型 | 说明 |
|---|---|---|
| `id` | BIGINT PK | 项目 ID |
| `owner_id` | BIGINT NOT NULL | 所有者账号，FK `users(id)` ON DELETE CASCADE |
| `organization_id` | BIGINT NULL | 组织项目所属组织，个人项目为空 |
| `name` | VARCHAR(200) NOT NULL | 名称（去首尾空白后非空） |
| `description` | TEXT NULL | 描述 |
| `state` | VARCHAR(16) NOT NULL | `open` / `closed`，默认 `open` |
| `version` | BIGINT NOT NULL | 乐观并发版本，默认 1；每次成功写入 +1 |
| `created_at` / `updated_at` | TIMESTAMP | |

索引：`idx_projects_owner_state (owner_id, state)`。

### `project_items`

| 字段 | 类型 | 说明 |
|---|---|---|
| `id` | BIGINT PK | 条目 ID |
| `project_id` | BIGINT NOT NULL | FK `projects(id)` ON DELETE CASCADE |
| `source_repo_id` | BIGINT NOT NULL | 对象当前所在仓库 ID，FK `repositories(id)` ON DELETE CASCADE |
| `object_type` | VARCHAR(16) NOT NULL | `issue` / `pr` |
| `object_id` | BIGINT NOT NULL | 源对象的数据库稳定 ID（不是仓库内编号） |
| `status` | VARCHAR(16) NOT NULL | `todo` / `in_progress` / `done`，默认 `todo` |
| `note` | TEXT NULL | 备注 |
| `version` | BIGINT NOT NULL | 乐观并发版本，默认 1 |
| `created_by` | BIGINT NOT NULL | FK `users(id)` ON DELETE CASCADE |
| `created_at` / `updated_at` | TIMESTAMP | |

索引与约束：

- `uq_project_item_object (project_id, object_type, object_id)` 保证同一项目只能收录同一对象一次。保留原 `uq_project_items_source` 索引，新增约束覆盖跨仓去重。
- `idx_project_items_project_status (project_id, status)`。
- `idx_project_items_source_repo (source_repo_id)`。

### 关联与删除语义

- 关联由 `project_id + object_type + object_id` 确定，不存仓库名、`owner/name` 或 Issue/PR 编号作为身份。
- Issue/PR 引用是多态的，因此不加外键；每次读取都会核对源对象仍存在、`repo_id == source_repo_id`，Issue 还需 `deleted_at IS NULL`，不满足则视为不可见（不出现在列表，也不计入任何计数）。
- 仓库软删除只是设置 `repositories.deleted_at`：条目不删除，但动态可见性过滤将其隐藏；原路径被新仓库重用时新仓库是新的 `repositories.id`，旧条目不会挂到新仓库上。
- 账号硬删除：`projects`、`project_items` 随用户外键级联删除，不阻断删除。
- 仓库硬删除（含账号删除时的仓库级联）：`project_items` 随 `source_repo_id` 级联删除，不阻断删除。
- 项目不提供删除 API；账号删除时随所有者级联。

### Issue 跨仓转移

- 转移在同一事务内改变所有关联条目的 `source_repo_id`、更新时间和版本，保留条目 ID、项目、状态和备注。关闭项目也随源对象重新定位，关闭状态不变。PR 与 Issue 使用不同的对象类型。
- 添加条目在写事务中再次锁定并检查 Issue 位置。转移前取得的条目版本无法覆盖转移后的新位置。旧仓库权限不足以读取转移后的条目。
- 升级时对同项目同 Issue 的多行按编辑时间、条目 ID 降序确定保留行。所有冲突行的原始状态、备注、来源和时间都写入 `project_item_transfer_conflicts`，随后保留行指向当前仓库。参见[运维说明](../operations.md)。

## 授权边界

- 所有 `/api/v1/projects` 路由需要认证；个人项目只允许其所有者访问。组织项目按当前成员身份和角色判定，源仓可见性在统计和分页之前检查。
- PAT scope：读取需要 `repo:read`，写入需要 `repo:write`（`repo` 与 `admin` 覆盖）。项目写入不移动 ref，`route_meta` 标为 `.open()`，仓库分支受限令牌可以写项目。
- 仓库受限 PAT：PAT 中间件允许 `repo` scope 令牌进入 `/projects` 家族（仅干净路径段），随后 handler 按条目重新核对令牌 `repo_allowlist` 是否包含源仓库**当前** `owner/name`。添加条目同样要求当前仓库在允许列表中。
- 条目可见性 = 项目权限 ∧ 源仓库存在且未软删除 ∧ `repo::service::can_read_repo(actor)` 当前允许 ∧ PAT 允许列表包含当前路径 ∧ 源 Issue/PR 仍存在且归属该仓库。每次请求实时计算，不在添加时缓存结论；权限缓存的失效沿用仓库权限既有失效路径（协作者/组织变更/改名/转移都会失效）。
- 列表、分页 `total`、项目 `item_count`、`status_counts` 全部在可见性过滤之后计算；隐藏仓库的标题、路径、数量都不会泄露。
- 仓库改名/转移后条目仍关联原 `source_repo_id`，返回的 `repo_owner`/`repo_name` 是当前路径；若转移后调用方失去读权限则条目消失。
- 关闭项目（`state=closed`）拒绝条目 `add / edit / remove`，返回 `409 PROJECT_CLOSED`；`reopen` 后恢复。项目 `edit / close / reopen` 在关闭状态下仍可用。

## 并发与版本

- 项目 `PATCH / close / reopen` 必须携带 `expected_version`；条目 `PATCH / DELETE` 必须携带 `expected_version`（DELETE 用查询参数）。条件更新 `WHERE id = ? AND version = ?`，0 行命中时区分：行仍在 → `409 VERSION_CONFLICT`，`error.details.current_version` 给出当前版本；行不存在 → `404`。
- 并发添加同一对象：唯一索引保证只有一个插入成功；失败方查询到已有条目后返回 `409 ITEM_ALREADY_EXISTS`。

## REST API（`/api/v1`）

| 方法 | 路径 | 说明 |
|---|---|---|
| POST | `/projects` | 创建项目 `{name, description?}` → 201 |
| GET | `/projects?state=open\|closed\|all&page=&per_page=` | 本人项目分页，含过滤后的 `item_count` / `status_counts` |
| GET | `/projects/{id}` | 项目详情与过滤后的统计 |
| PATCH | `/projects/{id}` | `{name?, description?, readme?, visibility?, expected_version}`；`description: null` 或 `readme: null` 清空对应字段 |
| POST | `/projects/{id}/close` | `{expected_version}` |
| POST | `/projects/{id}/reopen` | `{expected_version}` |
| GET | `/projects/{id}/items?query=&status=&type=issue\|pr&repo=owner/name&assignee=&label=&object_state=&archived=&page=&per_page=` | 先按当前权限过滤，再筛选、统计与分页。提供 `query` 或已有高级条件时，条目总数和状态计数均取匹配项；仅用旧基础筛选时保留项目可见统计 |
| POST | `/projects/{id}/items` | `{repo:"owner/name", type:"issue"\|"pr", number, expected_object_id?, status?, note?}` → 201；指定稳定对象 ID 不匹配时拒绝写入 |
| GET | `/projects/{id}/items/{item_id}` | 单条目（不可见按 404） |
| PATCH | `/projects/{id}/items/{item_id}` | `{status?, note?, archived?, expected_version}`；`note: null` 清空，归档不关闭项目或源对象 |
| DELETE | `/projects/{id}/items/{item_id}?expected_version=N` | 204 |

稳定错误码：`UNAUTHORIZED`(401)、`FORBIDDEN`(403)、`NOT_FOUND`(404)、`BAD_REQUEST`(400)、`VERSION_CONFLICT`(409，`details.current_version`)、`PROJECT_CLOSED`(409)、`ITEM_ALREADY_EXISTS`(409)。

## 兼容性

- 完全新增路由与表，不改 `/repos/{owner}/{name}/boards`、`ifg board`、`ifg project` 的行为、输出或 -R 语义。
- 能力接口 `GET /collaboration/capabilities` 的 `api_capabilities` 追加 `projects.v1`，旧服务端没有该项，`ifg projects` 据此提示升级而不回退到创建仓库看板。
- OpenAPI：新增路由与 DTO 均注册在 `openapi.rs`。
- 项目详情声明 `supports_item_filters`、`supports_item_archive` 和 `supports_stable_item_write`；新客户端在对应请求前确认能力，避免旧服务端忽略字段后误报成功。
- 新迁移 `m20261225_130000_project_item_archive` 为 `project_items.archived` 加默认 `false` 的非空列，不更改稳定身份索引。回退迁移标记保留该列和归档数据，重放幂等；完整降级需恢复升级前备份。

组织项目的能力探测使用 `GET /projects/capabilities/organization`。受限 PAT 不能管理项目角色、规划定义或草稿。仓库访问权变动、组织成员退出和 Issue 转移后须重新核对访问范围。

## 项目说明与组织可见性

`project_presentation` 能力启用后，项目查看和列表返回 `readme` 和 `visibility`。README 保存 Markdown 原文，最多 16,000 字符。项目管理员可用带版本的 PATCH 更新两项，凭据需允许跨仓项目设置操作。可见性的默认值为 `private`，沿用项目角色授权。组织项目可设为 `organization`，为本组织当前成员增加只读 viewer 权限。个人项目始终为 `private`，所有项目均要求认证。

仓库受限 PAT 继续依赖显式或继承角色，组织可见性本身不会扩大仓库受限凭据的项目范围。隐式 viewer 沿用 Agent 所有者上限和源仓实时授权，无源仓草稿及其复制需要显式或继承角色。项目恢复保留 README 与可见性，并按当前成员与源仓权限重新判定。结构复制从私有项目开始，README 留空。

`m20261227_510001_project_presentation` 在 `projects` 追加可空的 `readme` 和默认 `private` 的 `visibility`。回退服务二进制时保留列，旧版本按原角色规则读取。需要回退数据库结构时，从升级前备份恢复。

## 条目组合查询

`project_item_query` 支持隐式 AND 查询，例如 `is:issue is:open status:"In Progress" label:"needs review"`。条件包括 `is:issue`、`is:pr`、`is:open`、`is:closed`、`is:merged`，以及 `status:`、`assignee:`、`label:`、`source-repo:`、`archived:`。隐式 AND 的旧语法将裸词合并成短语，并拒绝互相冲突的同类条件。

`project_item_boolean_query` 增加大写 `OR`、显式 `AND`、单条件否定 `-` 和数值比较。例如 `status:done OR is:issue -label:"needs review" field:estimate:>=-2.5`。先应用否定，再应用隐式或显式 AND，最后应用 OR。括号没有分组含义。单引号和双引号保留空格，反斜杠转义下一个字符。布尔查询的裸词分别在标题、备注和规划字段值中搜索，可用引号指定短语。布尔查询最多 32 个条件及运算符，所有查询最多 1000 个字符。空条件、未知条件、缺少操作数和不闭合的引号返回 400。

源仓可靠性与可见性检查先执行。独立的 `archived` 参数先限制候选条目，OR 分支中的 `archived:` 再限制该分支。未指定归档条件时保留归档和未归档条目。其他独立筛选参数对整条查询结果生效。分页和各状态计数使用可见且匹配的条目，匹配多个分支的条目只计一次。

### 数值字段

`project_number_fields` 支持字段类型 `number`。在规划与草稿接口的 `field_values` 中使用十进制 JSON 字符串，保留原有 JSON 对象和字符串值结构。支持可选负号、最多 18 位整数和 9 位小数。负零保存为 `"0"`，前导零与小数末尾的零会规范化。超限、指数、非有限值和带空白的数字返回错误。JSON `null` 清空字段。模板复制保留字段类型，复制草稿或将草稿转为 Issue 会保留数值。

用 `field:KEY:2.5` 精确匹配数值，或者使用 `=`、`<`、`<=`、`>`、`>=`。例如 `field:estimate:-2.5..10` 是含端点的闭区间。字段未填写时，所有比较均返回假，`field:KEY:empty` 返回真，否定则反转该结果。零属于已填写。未定义字段、其他字段类型或非法范围返回 400。

## 后续

项目级活动流和跨仓看板视图。

## Associations, templates and recovery

A project manager can associate a repository they can write or a team in the
project's organization that they can administer. Use `GET /projects/{id}/links`
to list the associations visible to the caller. `PUT` and `DELETE` use the same
path with `kind` and `target` query parameters. Repeating a change returns
`changed: false`. Each association points to a stable target ID and uses its
current path for display. Project and repository permissions continue to be
evaluated independently of associations and individual Issue/PR item references.

Set or clear `is_template` at `PUT /projects/{id}/template` using the project
version. `GET /projects?templates=true` filters visible projects in the selected
namespace. Copying a template uses the same copy endpoint as any visible project.
`POST /projects/copy` copies field and iteration definitions. Pass
`drafts: true` to also copy unconverted drafts and their planning values, with
iteration IDs mapped to the new definitions. Destination projects start open.
Copies exclude Issue/PR items, conversion receipts, associations, template marks
and membership grants. The entire copy rolls back if any draft cannot be copied.

`DELETE /projects/{id}?expected_version=N` moves a project to the recycle bin.
It retains its ID, state, items, drafts, planning data, associations and grants.
A deleted project disappears from normal reads, writes, search and object
reference results. Current managers using unrestricted credentials may query
`GET /projects/deleted` and restore at `POST /projects/{id}/restore` with the
deleted version. An active project with the same name (case-insensitive) in that
namespace blocks restoration until the active project is renamed or deleted.
Existing active projects may still have duplicate names.

The capability document at `GET /projects/capabilities/organization` advertises
these operations as `project_lifecycle`. The database upgrade adds
`projects.is_template`, `projects.deleted_at`, and the `project_links` table.
To downgrade across that migration, restore a backup from before the upgrade.
