# Issue types and lifecycle

> 状态（0.12.1）：支持 Issue 类型、软删除和恢复。

Issue creation and editing accept `issue_type` with the values `bug`, `feature` and `task`. Setting or clearing the type requires repository write access. Omit `issue_type` to preserve it when editing, or send JSON `null` to clear it. Existing rows and issues created without a type have a null type. Repository detail advertises `supports_issue_type: true`.

The repository issue list and global issue search accept `issue_type=bug|feature|task|none`. The value `none` selects untyped issues. Global search requires `type=issues` and acknowledges the filter with `applied_filters: ["issue_type"]`.

Repository admins can list retained issues with `GET /repos/{owner}/{name}/issues/deleted`. This endpoint supports standard pagination. They can get the current identity and version with `GET /repos/{owner}/{name}/issues/{number}/lifecycle` and send a `PUT` to set `deleted`, passing `expected_issue_id` and `expected_updated_at`. Lifecycle paths resolve only current coordinates. A historical transfer number produces a 404. A mismatched identity, ambiguous number or stale version for a requested change produces a 409. Archived repositories permit inspection, while writes require an active repository. Each request uses current repository privileges.

Deleting keeps the issue ID, number, state, type, comments, attachments, project items and numbered claims. Repository listings, search, current issue links and counts hide tombstones. History redirects work while the destination is live and readable. Existing parent and dependency edges stay in the graph for cycle checks and appear only while both endpoints are live. A later parent change replaces the old edge. Duplicate links use stable IDs and appear only when the target is live and readable. Restoration exposes retained links through normal current permission checks. It never imports, reassigns or recycles an issue number.

Each effective transition writes an `issue.delete` or `issue.restore` audit event with the stable issue ID, current repository ID, number and actor in the same database transaction. Repeating a request for the current state after checking the issue ID emits no additional event. Save a pre-upgrade database backup for a downgrade because older binaries can expose retained rows incorrectly.
