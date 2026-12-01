import { request, qs, type RequestOptions } from './_base.svelte';

export interface SearchResult {
  result_type: string;
  id: number;
  title: string;
  excerpt: string | null;
  repo_owner: string | null;
  repo_name: string | null;
  state?: string | null;
  number?: number | null;
}

export interface SearchResponse {
  results: SearchResult[];
  total: number;
  page: number;
  per_page: number;
}

export interface CodeSearchResult {
  file_path: string;
  language: string;
  snippet: string;
}

export const search = {
  search: (q: string, type?: string, page?: number, perPage?: number, init?: RequestOptions) =>
    request<SearchResponse>(
      `/search${qs({ q, type: type || 'all', page, per_page: perPage })}`,
      init,
    ),
  code: (owner: string, repo: string, q: string, limit: number, offset: number, init?: RequestOptions) =>
    request<CodeSearchResult[]>(
      `/ai/repos/${owner}/${repo}/search/code${qs({ q, limit, offset })}`,
      init,
    ),
};
