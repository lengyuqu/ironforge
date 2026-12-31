# 数据、存储与附件

> 状态（0.12.1）：全部为已实现行为。事实来源：`crates/rg-db/`、`crates/rg-core/src/blob_storage/`、`crates/rg-core/src/repo/`、`crates/rg-http/src/api/`。
> 设计过程见 git 历史；这里只写当前契约。

## 1. 数据库后端

- 默认 SQLite；PostgreSQL / MySQL 通过 cargo feature（`db-postgres` / `db-mysql`）编入，按 `database_url` 的 scheme 选择。
- 迁移由 SeaORM 在启动时执行；同一套迁移支持三种后端。
- 全文检索按后端实现：SQLite FTS5、PostgreSQL `tsvector` + GIN、MySQL FULLTEXT；不降级为 `LIKE`。
- 不提供 SQLite → PostgreSQL/MySQL 的数据迁移工具；换后端只适用于新部署。
- 跨后端 SQL 注意：
  - MySQL 不支持 `ON CONFLICT DO NOTHING`；
  - MySQL 时间戳只存整秒，排序不能只靠 `(created_at, id)`；
  - SQLite 下「先读后写」的长事务在并发时可能返回 500，写路径要缩短事务或重试。

## 2. Blob 存储

`rg-core::blob_storage` 是二进制对象的统一边界，数据库只存 `BlobKey`（或可确定性派生的 key），本地磁盘只是当前 backend。

接口：`put`、`put_file`（流式）、`get`、`metadata`、`exists`、`delete`（幂等）、`list(prefix)`、可选的 `local_path`。

本地后端写入流程：目标目录内写随机临时文件 → `flush + sync_all` → rename。读者不会看到半成品。key 做长度、控制字符、绝对路径、空段、`.`/`..`、隐藏段、反斜杠校验；读写删除会 canonicalize 并拒绝越过 backend root 的 symlink。

对象键（用户可控段逐段 percent-encode）：

| 类型 | 键 |
|---|---|
| LFS | `lfs/{owner}/{repo}/{oid[0..2]}/{oid}.zst` |
| Package | `packages/{owner}/{repo}/{type}/{name}/{version}/{filename}` |
| OCI blob | `oci/{owner}/{repo}/blobs/sha256/{hash[0..2]}/{hash}` |
| OCI manifest | `oci/{owner}/{repo}/manifests/sha256/{hash}` |
| CI artifact | `artifacts/jobs/{job_id}/{uuid}-{name}` |
| Release asset | `releases/{owner}/{repo}/{release_id}/{asset_id}/{filename}` |
| 附件 | `attachments/{repo_id}/{uuid}/{filename}` |
| Archive cache（预留） | `archives/{repo_id}/{commit_sha}/{format}` |

一致性：没有分布式事务，采用补偿写入——先发布 Blob，再写 DB；DB 失败立即删 Blob。删除先删 Blob 再删 DB，DB 失败尝试恢复。`list` 与 DB 清单的差集用于发现 orphan 与 dangling。历史绝对路径仍可读，但**兼容读取不等于迁移完成**。

## 3. 附件

`attachments` 用四个外键表达归属：Issue、Pull Request、Issue Comment、Review Comment。每行带 `repo_id`，读取/下载/删除都校验「仓库 + 目标 + 附件」三层归属；跨仓或错配返回 404。

- 单文件 ≤100 MiB；仓库默认总配额 1 GiB；扩展名白名单；文件名 ≤255 字节；拒绝路径、控制字符和空文件。
- 上传与删除允许目标作者或仓库写者；列表与下载走仓库读权限。
- Issue 使用 Gitea 兼容的 `/repos/{owner}/{repo}/issues/{number}/assets` 与 `/issues/comments/{comment_id}/assets`；PR/Review Comment 使用 `/pulls/{number}/assets` 与 `/pulls/comments/{comment_id}/assets`。
- 上传先原子发布 Blob 再写 DB；删除时先临时备份 Blob，Blob 删成功再删 DB，DB 失败则恢复 Blob。

### 议题文档和链接

`issue_artifacts` 保存当前标题、版本和删除状态。`issue_artifact_versions` 保存不可变的内容快照、操作者、时间及历史回滚来源。两表与生命周期审计在同一事务中写入。删除、恢复删除和回滚历史各生成一个版本。文档按稳定 Issue ID 归属。Issue 软删除期间隐藏文档、回收站和历史，转移后仅能从新坐标访问，物理清理 Issue 时级联清理文档及版本。

仓库详情通过 `supports_issue_artifacts` 声明基本功能，通过 `supports_issue_artifact_lifecycle` 声明类型过滤、回收站和生命周期功能。使用 `/repos/{owner}/{name}/issues/{number}/artifacts` 列举或创建，`type` 过滤格式，`deleted=true` 列举回收站。单项读取可传 `version`，`/history` 按版本倒序提供审核元数据。软删除期间仅能读取回收站与历史元数据，正文在恢复后可读。删除使用单项 `DELETE`，恢复使用 `POST /restore`，指定旧版另存为当前版本使用 `POST /restore-version`。

编辑与生命周期写入都需要 `expected_version`。写请求接受 `Idempotency-Key`，按 Issue、用户和凭据区分，重放前重新核实当前权限。文档处于回收站时，含正文的旧回执返回 404。删除回执只返回当次删除产生的版本，即使后来恢复也不会再次删除。Issue 作者和仓库写者可写，已锁定 Issue 限仓库写者。

文档以 UTF-8 源文本存储，支持纯文本和 Markdown。链接只保存 HTTP(S) 地址。标题、正文和 URL 分别限制为 256 字节、32 KiB 和 2048 字节。生命周期迁移只新增列，保留旧版本。必须回退到不认识删除状态的旧二进制时，先恢复与旧版本配套的升级前备份。旧二进制直接连到升级后的数据库会把已软删除的文档列为可见。

## 4. 议题与 PR 模板

只从**默认分支**读取，不执行工作区文件、不跟随符号链接。

- Issue 模板目录顺序：`ISSUE_TEMPLATE` → `.gitea/ISSUE_TEMPLATE` → `.github/ISSUE_TEMPLATE` → `.gitlab/ISSUE_TEMPLATE`（也支持 `issue_template`），读取目录直属 `*.md`、`*.yaml` 和 `*.yml`。仓库根目录、`.gitea` 和 `.github` 下也支持独立的 `ISSUE_TEMPLATE.yaml` / `ISSUE_TEMPLATE.yml` 及小写文件名。
- chooser 配置：`.gitea` 或 `.github` 模板目录下的 `config.yaml` / `config.yml`。
- PR 模板：根目录 → `.gitea` → `.github` 的 `PULL_REQUEST_TEMPLATE.md` / `pull_request_template.md`，取第一个匹配。
- 单文件 ≤1 MiB，必须 UTF-8；无效文件不进列表并记录日志。
- 支持 YAML front matter：`name`、`about`（兼容 `description`）、`title`、`labels`、`assignees`、`ref`；解析失败按普通 Markdown 处理。
- YAML Issue 表单支持 Markdown 说明、单行和多行输入、下拉选择和复选框。提交时由服务端验证答案并生成 Markdown 正文。客户端提交模板文件名和 Git blob ID，文件变动后需重新打开表单。
- 接口：`/issue_templates`、`/issue_config`、`/issue_config/validate`、`/pull_request_template`（不存在返回 204）。

模板继承、实例级默认模板、非默认分支模板都**未实现**。

## 5. 备份边界

完整恢复必需：数据库快照、Git 仓库目录、配置、密钥/版本清单，以及 durable Blob namespace（LFS、Package、OCI、Artifact、Release、附件）。

不进入必需集合：临时上传、`.tmp` 文件、CI Cache（可再生）。恢复顺序：Blob 对象 → 数据库 → Git 仓库 → 配置 → 一致性校验与协议抽查。

## 6. 不变量

1. 数据库只存 BlobKey；本地绝对路径不是对象身份。
2. 所有 key 经校验与编码；删除只接受已验证 key 或受 root 保护的 legacy 路径。
3. Blob 与 DB 之间用补偿而非分布式事务；失败要留下可发现、可修复的差集。
4. 附件与模板的跨仓库探测统一 404，不泄露存在性。

## 7. 外部仓库导入

- 导入排队前校验目标仓库的写入权限或目标命名空间的建仓权限。后台写入前重新校验目标身份、权限和可见性。私有来源或可见性未知的来源默认建为私有仓库，已有公开仓库拒绝此类导入。
- 新克隆的默认分支随来源 HEAD 设置，已有非空目标保留自己的默认分支。
- GitHub 和 Gitea 的 PR 通用评论进入对应 PR。GitLab MR 只引用已映射的来源仓库，无法映射的 fork MR 计入 `prs_skipped_unmapped_source`。
- CNB 的 Issue、PR 及其评论和评审以对象为单位写入。元数据获取或写入失败时，任务以 `partial` 结束，`stats.failures` 记录对象类型、可用的源编号和原因代码。原发起人可通过 `POST /api/v1/imports/{id}/retry` 补导失败项，目标写入权限在排队和执行时均重新检查。当失败明细达到存储上限时，报告还会记录剩余对象的补导起点。
- 导入创建目标仓库时沿用来源的 `description`、`topics`、`site`、`license` 和默认分支，已存在的目标不被覆盖；`stats.repo_metadata_fields_applied` 记录应用的字段数。`internal` 可见性没有独立模型，按私有仓库处理。
- 发布资源由 `import_release_assets`（默认开启）控制：GitHub/Gitea 下载 release asset，GitLab 下载 release links 并把生成的 source archives 计入 `release_assets_skipped`。单个资源失败记入 `stats.failures`（`object = release_asset`，`reason = download | write`），其余资源继续导入。
- Webhook 由 `import_webhooks`（默认关闭，列出源 hook 需要管理权限）控制：只重建 URL、事件和启用状态，不复制签名密钥；`stats.webhooks_imported` 与 `stats.webhooks_secret_reentry_required` 计数相同，提示运维在目标仓库手工补填密钥。源 hook 列表读取失败时任务记为 `partial`（`object = webhook`，`reason = fetch_list`）。
- 重试不限于 CNB：任何平台只要任务以 `partial` 结束且存在可重试失败项，都会重新执行导入；标签、里程碑、Issue、PR、Release、Release 资源和 Webhook 按来源标识去重，只补缺失项。`POST /repos` 的响应与读取接口一样包含 `settings_version`，客户端创建后可直接发起受版本保护的设置更新。
