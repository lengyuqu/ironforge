import { request, qs, type PaginatedResponse } from './_base.svelte';
import type { TimeEntry } from '$lib/types/entities';

export const timeTracking = {
  list: (owner: string, repo: string, issueNumber: number, page?: number, perPage?: number, signal?: AbortSignal) =>
    request<PaginatedResponse<TimeEntry>>(`/repos/${owner}/${repo}/issues/${issueNumber}/time${qs({ page, per_page: perPage })}`, { signal }),
  add: (owner: string, repo: string, issueNumber: number, data: { duration_minutes: number; description?: string }) =>
    request<TimeEntry>(`/repos/${owner}/${repo}/issues/${issueNumber}/time`, {
      method: 'POST',
      body: JSON.stringify(data),
    }),
  total: (owner: string, repo: string, issueNumber: number, signal?: AbortSignal) =>
    request<{ total_minutes: number; total_formatted: string }>(`/repos/${owner}/${repo}/issues/${issueNumber}/time/total`, { signal }),
  delete: (owner: string, repo: string, issueNumber: number, id: number) =>
    request<void>(`/repos/${owner}/${repo}/issues/${issueNumber}/time/${id}`, { method: 'DELETE' }),
};
