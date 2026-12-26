# 发布目标与 Git 标签清理

仓库详情的 `supports_release_ref_changes` 表明服务端支持以下接口。两个预检都需要仓库写权限。旧的发布 PATCH 和 DELETE 路径继续服务旧客户端。

## 条件修改目标

`GET /repos/{owner}/{name}/releases/{id}/target?target=...` 返回 `expected` 和解析出的 `commit_sha`。目标可用分支名、`refs/heads/...` 或完整提交 ID。完整 ID 必须从仓库分支或标签可达。选择分支名时只查询分支命名空间。

向同一路径 PATCH，提交原始 `target`、预检结果 `expected`、`expected_commit_sha` 及可选的发布元数据。服务端在写入时重新解析并核对发布、Git 标签原始对象和提交。通过后在同一事务写入固定提交 ID 与元数据，支持将草稿发布并显式指定为 latest。

只有请求到达时仍是草稿的发布可更换目标。已经发布且目标一致时，可随请求更新元数据。已有 Git 标签时，新目标必须等于标签剥离后指向的提交，适用于轻量和附注标签。历史草稿可通过指定这个提交修正记录。需要选择不同提交时，请另建草稿并使用新标签。有已存储的发布者签名或构建来源记录时，服务端拒绝改变目标，包括证明已失效的情况。

## 条件清理标签

`GET /repos/{owner}/{name}/releases/{id}/cleanup-tag` 返回确认快照。向同一路径 POST 完整回传快照。若类型、目标或原始对象不合预期，服务端拒绝删除。标签存在时，服务端检查标签保护、指向的提交与发布记录是否一致，以及其他发布或 Git ref 是否共用标签。该操作对关联发布者签名或构建来源记录的发布拒写。

发布删除先在数据库事务内提交。服务端再次检查权限、标签保护和共享引用，再对标签的原始对象执行 Git 条件删除。附注标签提交的是标签对象 ID，不是剥离后的提交 ID。Git 仓库内另一个 ref 即使指向同一提交，也可以拥有独立的附注对象。Git 对象 ID 无法区分指向同一对象的同名 ref 被重新写入的历史。

HTTP 200 返回 `release_deleted`、`tag_status` 和 `expected_tag_object_sha`。标签状态为 `deleted` 或 `absent` 时，清理请求已达成预期。其他状态为 `retained`、`changed`、`missing`、`forbidden` 或 `unconfirmed`，附标签阶段的 HTTP 状态和恢复建议。收到部分成功时，用 Git 读取当前对象并核对原始 ID。确认有权限且现值仍符合预期时，可通过带 `expected_sha` 的 `POST /repos/{owner}/{name}/refs/tags/delete` 单独清理。普通发布 DELETE 保留 Git 标签。

实现入口在 [release_refs.rs](../crates/rg-http/src/api/release_refs.rs)、[release service](../crates/rg-core/src/release/service.rs) 和 [ref_changes.rs](../crates/rg-core/src/release/ref_changes.rs)。交叉存储操作使用仓库引用锁和现有 SQL 写锁。
