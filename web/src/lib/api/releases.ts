import { API_BASE, downloadApiFile, request, qs, type PaginatedResponse, type RequestOptions } from './_base.svelte';
import type { Release } from '$lib/types/entities';

export interface ReleaseAsset {
  id: number;
  release_id: number;
  filename: string;
  size: number;
  content_type: string;
  download_count: number;
  uploader_id: number;
  created_at: string;
}

function contentDispositionAttachment(filename: string): string {
  return `attachment; filename*=UTF-8''${encodeURIComponent(filename || 'package')}`;
}

export const releases = {
  list: (owner: string, repo: string, page?: number, perPage?: number) =>
    request<PaginatedResponse<Release> & { effective_latest_id?: number | null }>(`/repos/${owner}/${repo}/releases${qs({ page, per_page: perPage })}`),
  get: (owner: string, repo: string, id: number) =>
    request<Release>(`/repos/${owner}/${repo}/releases/${id}`),
  publishedByTag: (owner: string, repo: string, tag: string, options?: RequestOptions) =>
    request<Release>(
      `/repos/${encodeURIComponent(owner)}/${encodeURIComponent(repo)}/releases/tags/${encodeURIComponent(tag)}?published_only=true`,
      options,
    ),
  create: (owner: string, repo: string, data: { tag_name: string; title: string; body?: string; target_commitish?: string; is_draft?: boolean; is_prerelease?: boolean }) =>
    request<Release>(`/repos/${owner}/${repo}/releases`, {
      method: 'POST',
      body: JSON.stringify(data),
    }),
  update: (owner: string, repo: string, id: number, data: { title?: string; body?: string; is_draft?: boolean; is_prerelease?: boolean }) =>
    request<Release>(`/repos/${owner}/${repo}/releases/${id}`, {
      method: 'PATCH',
      body: JSON.stringify(data),
    }),
  delete: (owner: string, repo: string, id: number) =>
    request<void>(`/repos/${owner}/${repo}/releases/${id}`, { method: 'DELETE' }),
  listAssets: (owner: string, repo: string, releaseId: number, options?: RequestOptions) =>
    request<ReleaseAsset[]>(`/repos/${owner}/${repo}/releases/${releaseId}/assets`, options),
  uploadAsset: (owner: string, repo: string, releaseId: number, file: File) =>
    request<ReleaseAsset>(`/repos/${owner}/${repo}/releases/${releaseId}/assets`, {
      method: 'POST',
      headers: {
        'Content-Type': file.type || 'application/octet-stream',
        'Content-Disposition': contentDispositionAttachment(file.name || 'asset'),
      },
      body: file,
    }),
  getAsset: (owner: string, repo: string, assetId: number) =>
    request<ReleaseAsset>(`/repos/${owner}/${repo}/releases/assets/${assetId}`),
  assetDownloadUrl: (owner: string, repo: string, assetId: number) =>
    `${API_BASE}/repos/${encodeURIComponent(owner)}/${encodeURIComponent(repo)}/releases/assets/${assetId}/download`,
  downloadSource: (owner: string, repo: string, id: number, format: 'zip' | 'tar.gz') =>
    downloadApiFile(
      `/repos/${encodeURIComponent(owner)}/${encodeURIComponent(repo)}/releases/${id}/archive/source.${format}`,
      `${repo}-${id}.${format}`,
    ),
  downloadAsset: (owner: string, repo: string, assetId: number, filename: string) =>
    downloadApiFile(
      `/repos/${encodeURIComponent(owner)}/${encodeURIComponent(repo)}/releases/assets/${assetId}/download`,
      filename || 'asset'
    ),
  deleteAsset: (owner: string, repo: string, assetId: number) =>
    request<void>(`/repos/${owner}/${repo}/releases/assets/${assetId}`, { method: 'DELETE' }),
};
