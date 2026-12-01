import { request, qs, type PaginatedResponse, type RequestOptions } from './_base.svelte';
import type { WikiPage, WikiPageSummary, WikiRevision, WikiRevisionSummary } from '$lib/types/entities';

export const wiki = {
  list: (owner: string, repo: string) =>
    request<WikiPageSummary[]>(`/repos/${owner}/${repo}/wiki`),
  get: (owner: string, repo: string, title: string) =>
    request<WikiPage>(`/repos/${owner}/${repo}/wiki/${encodeURIComponent(title)}`),
  create: (owner: string, repo: string, title: string, content: string, message?: string) =>
    request<WikiPage>(`/repos/${owner}/${repo}/wiki`, {
      method: 'POST',
      body: JSON.stringify({ title, content, message }),
    }),
  update: (owner: string, repo: string, title: string, content: string, expectedVersion: string, message?: string) =>
    request<WikiPage>(`/repos/${owner}/${repo}/wiki/${encodeURIComponent(title)}`, {
      method: 'PATCH',
      body: JSON.stringify({ content, message, expected_version: expectedVersion }),
    }),
  remove: (owner: string, repo: string, title: string) =>
    request<{ message: string }>(`/repos/${owner}/${repo}/wiki/${encodeURIComponent(title)}`, {
      method: 'DELETE',
    }),
  history: (owner: string, repo: string, title: string) =>
    request<WikiRevision[]>(`/repos/${owner}/${repo}/wiki/${encodeURIComponent(title)}/history`),
  revision: (owner: string, repo: string, title: string, revId: number) =>
    request<WikiRevision>(`/repos/${owner}/${repo}/wiki/${encodeURIComponent(title)}/revisions/${revId}`),
  listRevisions: (owner: string, repo: string, title: string) =>
    request<WikiRevision[]>(`/repos/${owner}/${repo}/wiki/${encodeURIComponent(title)}/history`),
  listRevisionSummaries: (owner: string, repo: string, title: string, page: number, perPage: number, options?: RequestOptions) =>
    request<PaginatedResponse<WikiRevisionSummary>>(
      `/repos/${owner}/${repo}/wiki/${encodeURIComponent(title)}/history${qs({ summary: true, page, per_page: perPage })}`,
      options,
    ),
  getRevision: (owner: string, repo: string, title: string, revId: number, options?: RequestOptions) =>
    request<WikiRevision>(`/repos/${owner}/${repo}/wiki/${encodeURIComponent(title)}/revisions/${revId}`, options),
};
