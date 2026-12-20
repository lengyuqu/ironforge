import { request } from './_base.svelte';

/** A reserved draft branch namespace (`refs/heads/agent/<id>/`). */
export interface DraftNamespace {
  id: number;
  repo_id: number;
  /** The reserved directory, with the trailing slash (`agent/42/`). */
  prefix: string;
  owner_user_id: number;
  ttl_secs: number;
  /** The moment pushes stop being accepted. */
  expires_at: string;
  /** The moment the branches are deleted: expires_at + grace_secs. */
  delete_due_at: string;
  grace_secs: number;
  /** active | expiring | deleted */
  state: string;
  extended_count: number;
  created_at: string;
}

export const agentDrafts = {
  list: (owner: string, repo: string) =>
    request<DraftNamespace[]>(`/repos/${owner}/${repo}/agent-drafts`),
  create: (owner: string, repo: string, prefix: string, ttlSecs: number, graceSecs?: number) =>
    request<DraftNamespace>(`/repos/${owner}/${repo}/agent-drafts`, {
      method: 'POST',
      body: JSON.stringify({
        prefix,
        ttl_secs: ttlSecs,
        ...(graceSecs === undefined ? {} : { grace_secs: graceSecs }),
      }),
    }),
  /** Extend a namespace. Never shortens; the deadline is capped at 4 × the TTL. */
  extend: (owner: string, repo: string, id: number, ttlSecs: number) =>
    request<DraftNamespace>(`/repos/${owner}/${repo}/agent-drafts/${id}`, {
      method: 'PATCH',
      body: JSON.stringify({ ttl_secs: ttlSecs }),
    }),
  /** Close the gate now; the branches go after the grace period. */
  close: (owner: string, repo: string, id: number) =>
    request<void>(`/repos/${owner}/${repo}/agent-drafts/${id}`, { method: 'DELETE' }),
};