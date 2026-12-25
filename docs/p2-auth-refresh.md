# P2 C 组 · 凭据元数据与组织访问诊断（服务端）

本文件记录 IronForge 侧新增的两个只读接口、权限边界和后续组织级授权协议
设计。CLI 侧命令与完整测试说明见 `ifg` 仓库的 `docs/p2-auth-refresh.md`。

## 接口

### `GET /api/v1/users/me/credential`

自省当前请求所出示凭据的元数据（不是 token 列表，不接受 token id）。

- 授权边界：路由声明为 `route_meta::self_info("/users/me/credential")`
  （`PatScope::Public`，handler 自行认证），使任意有效 PAT（包括无法访问
  `/users/me` 的仓库受限 `repo:read` PAT）可以读取*自己的*元数据；不改变
  现有任何路由的 scope/allow-list 校验逻辑，不扩大 token 对其它数据的访问。
- 有效 PAT：PAT 中间件转换为带 `tid` 的会话 JWT，handler 查 token 行和账号；
  普通会话：`validate_session`；过期 PAT：中间件不转换时 handler 用 SHA-256
  哈希定位 token 行，返回 `state: "expired"`（仍要求活跃账号）；未知 token
  或无效 JWT 返回 401。禁止返回 token 明文或他人信息。
- 响应（`CredentialInfo`）：
  `{ kind: "personal_access_token"|"session", state: "active"|"expired",
  user_id, username, token: { id, name, scopes: [..], repos: null|[..],
  refs: null|[..], expires_at: null|RFC3339, created_at, last_used_at } | null }`。
  `repos`/`refs` 为 `null` 表示无限制；`scopes` 为规范化数组；`expires_at`
  为 `null` 表示不过期。

### `GET /api/v1/orgs/{name}/access`

只读组织访问诊断，登录用户调用，路由 scope 为 `repo:read`（`repo("/orgs/{name}/access")`）。
因此仓库受限 PAT 或缺少 `repo:read` 的 token 会由现有 PAT 中间件返回 403，
而不是被放大到组织范围。

响应（`OrgAccessResponse`）：

- `organization`: `{name, visibility}`（仅可读组织才会返回 200）
- `request`: `{authorized: true, required_scope: "repo:read", credential,
  scopes, repo_restricted, repos}` — 本次请求的凭据授权事实；普通会话的
  `scopes`/`repo_restricted` 为 `null`
- `membership`: `{is_member, role}` — 仅当前账号自身身份，不列成员
- `access`: `{can_read_org, can_admin_org}` — 不提供组织级写权限推断
- `repositories`: 仅当前账号可读的仓库
  `{name, full_name, visibility, archived, can_read, can_write, can_admin}`；
  不可读仓库被省略且不计数

私有组织非成员与不存在组织统一返回 404（不泄漏存在性）；断网由客户端归类。

## 边界与兼容

- 未新增数据库表/迁移、未修改现有认证与权限判定函数；仅在 `route_meta`
  增加两个路由声明，并更新路由元数据测试中“旧表 oracle”对本组自省路由的
  显式例外。
- 未扩大任何现有令牌权限：`/users/tokens` 等接口仍需 `user` scope 与自身
  归属检查；`/orgs/{name}/access` 仍需 `repo:read` 且受仓库 allow-list 约束。
- OpenAPI：两个新路由已加入 `openapi.rs` 的 `paths(...)` 与 schemas，随
  `/api-docs/openapi.json` 输出。`ifg` 固定快照尚未同步，暂时登记在 `ifg`
  的 `fixtures/openapi/uncovered.txt`，下轮同步快照时移除。
- 旧服务端无这两个路由：`ifg` 在元数据接口 404/405（受限 token 旧服务端
  403）时将资料标为 unknown；`auth refresh` 无法验证约束时失败关闭。

## 测试

```sh
cargo test --locked -p rg-http --test p2_auth_refresh_tests
```

覆盖：会话/普通 PAT/仓库受限 PAT/过期 PAT/未知 token 的元数据响应与权限
边界；组织诊断对 owner、普通成员、非成员、私有组织 404、公开组织隐藏私有
仓库、受限 PAT 403、user-only token 403、移除成员后重新不可见的分离验证。

## 后续协议设计：组织级授权与可变 scope（本轮未实现）

本轮保持固定 scope 集合，不模拟 scope 增减成功，不改 GPG/SSO/认证策略。
后续协议建议：

1. **独立组织授权实体**：`organization_grants(id, org_id, user_id, client_id,
   scopes[], repo_allowlist[], expires_at, revoked_at, approval_ref)`；
   有效权限 = 用户自身仓库权限 ∩ 组织授权 ∩ token scope；不把组织成员身份
   直接解释为组织范围写权限。
2. **显式同意**：新增/扩大 scope 或仓库集合只能通过用户明确批准的流程
   （Web 同意页或设备流确认）生成新授权版本，批准页展示 diff（scope、
   仓库、有效期）；CLI 不能自动同意。
3. **收窄**：客户端可请求当前授权子集（去 scope、缩小仓库列表、缩短有效期），
   立即生效并记录审计；收窄不需要扩大审批。扩大只能提交待审批请求。
4. **撤销**：用户或组织管理员撤销授权后，该授权派生的会话/令牌立即失效
   （授权版本号参与校验），保留撤销时间与原因供审计和 `auth status` 显示。
5. **审计**：记录授权创建、扩大申请、批准/拒绝、收窄、撤销事件的操作者、
   目标用户、组织、client、scope/仓库 diff、approval reference 与时间；
   不记录令牌明文。
6. **迁移与门禁**：作为独立迁移与认证改动走 `.ai/guardrails.md` 审批；
   新 scope 必须同时更新 `pat_scope` 与 `route_meta` 并通过路由元数据漂移
   测试，禁止以固定 scope 假实现“可变 scope”。
