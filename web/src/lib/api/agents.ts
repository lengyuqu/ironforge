import { request } from './_base.svelte';
import type { AccessToken, CreatedToken } from './tokens';

/** 一个 Agent 账号（由当前用户拥有）。 */
export interface AgentInfo {
  id: number;
  username: string;
  kind: string;
  owner_user_id: number;
  description?: string | null;
  is_active: boolean;
  created_at: string;
}

export const agents = {
  list: (signal?: AbortSignal) => request<AgentInfo[]>('/agents', { signal }),
  get: (username: string) =>
    request<AgentInfo>(`/agents/${encodeURIComponent(username)}`),
  create: (name: string, description?: string) =>
    request<AgentInfo>('/agents', {
      method: 'POST',
      body: JSON.stringify({ name, ...(description ? { description } : {}) }),
    }),
  update: (username: string, data: { description?: string; is_active?: boolean }) =>
    request<AgentInfo>(`/agents/${encodeURIComponent(username)}`, {
      method: 'PATCH',
      body: JSON.stringify(data),
    }),
  remove: (username: string) =>
    request<void>(`/agents/${encodeURIComponent(username)}`, { method: 'DELETE' }),
  listTokens: (username: string) =>
    request<AccessToken[]>(`/agents/${encodeURIComponent(username)}/tokens`),
  createToken: (
    username: string,
    name: string,
    options: { scopes?: string; expires_at?: string; repos?: string[]; refs?: string[] } = {},
  ) =>
    request<CreatedToken>(`/agents/${encodeURIComponent(username)}/tokens`, {
      method: 'POST',
      body: JSON.stringify({
        name,
        scopes: options.scopes,
        expires_at: options.expires_at,
        ...(options.repos && options.repos.length ? { repos: options.repos } : {}),
        ...(options.refs && options.refs.length ? { refs: options.refs } : {}),
      }),
    }),
  deleteToken: (username: string, id: number) =>
    request<void>(`/agents/${encodeURIComponent(username)}/tokens/${id}`, {
      method: 'DELETE',
    }),
};