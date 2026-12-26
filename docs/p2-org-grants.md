# Organization grants

Status: organization grant REST protocol version 1.

An organization grant has one stable ID per organization, subject and client. Version changes invalidate the prior version's sessions. The first request creates a pending record. A replacement request records the exact base version and the proposed bounds. It leaves the effective version in place while it waits for review.

| State | Effective access |
| --- | --- |
| Pending, denied or review expired | The previously approved version, if it is still active |
| Approved | Current version, current membership and the approved ceiling |
| Narrowed | A strict subset with a new version |
| Revoked, expired or original membership removed | No live grant session |

A grant always has an explicit list of stable repository IDs. An empty list grants access to zero repositories. Write implies read. The grant never changes an organization membership or repository role. The effective result is the intersection of the grant and the account's current repository permissions, the Agent owner's current membership and permissions, the organization role and team mappings, and the source PAT's scope, repository and ref restrictions.

## Management and consent

A PAT can create a request for its own account within the credential's bounds. A human user reviews and decides the request in an authenticated browser at `/settings/org-grants`. For an Agent, the active human owner is the reviewer. A consent page shows the current and proposed permission, names of visible repositories, expiration, organization and client. The server revalidates the request, its base version, original membership and source credential at decision time. Existing membership must match the membership ID captured at request time, including the owner membership ID for an Agent.

The organization administrator may list, inspect and revoke grants in the organization. A member may inspect and revoke their own grant. All scope changes use an expected version. The change and its audit event are committed together. A late decision on a stale request cannot reopen the authorization. The original request UUID is safe to retry with identical input. Audit records contain subject, actor, organization, scope changes, approval reference, source IP when available and a timestamp. API responses apply current repository visibility to audit data.

## Scope of a derived session

A derived session binds the exact grant version, user, source PAT and expiration. The server stores a hash of the opaque credential. It resolves repository names through the existing repository resolver and compares stable repository and organization IDs. Existing role and route checks still run. The organization grant credential is confined to explicitly registered REST operations.

| Entry | Version 1 policy |
| --- | --- |
| Grant repository list | Only currently readable repositories in the explicit approved set |
| Repository detail and Issue list | Read scope, allowed stable repository ID and ordinary read permission |
| Issue creation | Write scope, allowed stable repository ID and ordinary repository write permission |
| Git Smart HTTP, SSH, CI, OCI, MCP, LFS and other endpoints | Existing credentials retain their current semantics. The derived credential has no authentication authority on these surfaces |

Authorization checks read the current grant version without relying on a cached grant decision. A request that passed the check before revocation may finish. Requests entering the check after the revocation commit cannot use the revoked version.

## Storage and recovery

The migration adds four tables with matching SeaORM entities.

| Table | Entity | Contents |
| --- | --- | --- |
| `organization_grants` | `organization_grant` | Stable identity, version, granted bounds and member binding |
| `organization_grant_requests` | `organization_grant_request` | Proposed bounds, base version, requester and review state |
| `organization_grant_sessions` | `organization_grant_session` | Credential hash, version, parent PAT and expiration |
| `organization_grant_events` | `organization_grant_event` | Append-only history of transitions |

Schema recovery uses the verified pre-upgrade backup. Migration verification starts from an empty database or a database built up to the immediate predecessor by migration name. Exercise bootstrap, old data, reapplication, restart, concurrency and deletion cleanup separately on SQLite, PostgreSQL 17 and MySQL 8.0.

## Integration with other groups

A new endpoint is outside the grant session's REST scope until its exact method and route are registered. For a direct repository operation, register the required read or write scope and resolve the current repository and organization to stable IDs before admission. An aggregate endpoint must use authorization-aware filters before pagination and counts. For operations that act on more than one repository, check each source and destination. Global IDs and aliases also need stable organization and repository resolution. Organization administration, workflow configuration, secrets, task identities and artifact administration require separate action semantics.
