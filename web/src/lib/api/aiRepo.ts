import { qs, request } from './_base.svelte';

/** POST /ai/repos/{owner}/{name}/index — what both index passes wrote. */
export interface AiIndexReport {
  indexed_files: number;
  commit_sha: string;
  commit_id: number;
  definitions_written: number;
  pruned_commits: number;
}

export interface AiMapItem {
  name: string;
  kind: string;
  start_line: number;
  end_line: number;
  signature: string;
  exported: boolean;
  children?: AiMapItem[];
}

export interface AiMapDirectory {
  /** Repository-relative directory path; empty string is the repository root. */
  path: string;
  files: number;
  languages: string[];
}

export interface AiMapFile {
  path: string;
  language: string;
  items: AiMapItem[];
  items_omitted?: boolean;
  notice?: string | null;
}

export interface AiMapSkipped {
  path: string;
  reason: string;
}

/** GET /ai/repos/{owner}/{name}/map */
export interface AiRepoMap {
  ref: string;
  commit_sha?: string | null;
  budget: number;
  estimated_tokens: number;
  truncated: boolean;
  directories: AiMapDirectory[];
  files: AiMapFile[];
  skipped: AiMapSkipped[];
}

export interface AiSymbolItem {
  name: string;
  kind: string;
  path: string;
  start_line: number;
  end_line: number;
  signature?: string | null;
  /** exact — the name matches verbatim; name_match — a prefix candidate. */
  confidence: string;
}

export interface AiSymbolsResponse {
  commit_sha: string;
  /** The index for this commit is known to be incomplete. */
  partial: boolean;
  limitations: string[];
  items: AiSymbolItem[];
}

export const aiRepo = {
  /** Rebuild the full-text and symbol indexes. Needs repository write access. */
  index: (owner: string, repo: string, commitSha?: string) =>
    request<AiIndexReport>(`/ai/repos/${owner}/${repo}/index`, {
      method: 'POST',
      body: JSON.stringify(commitSha ? { commit_sha: commitSha } : {}),
    }),
  map: (owner: string, repo: string, params: { ref?: string; path?: string; budget?: string } = {}) =>
    request<AiRepoMap>(
      `/ai/repos/${owner}/${repo}/map${qs({ ref: params.ref, path: params.path, budget: params.budget })}`,
    ),
  symbols: (
    owner: string,
    repo: string,
    params: { name?: string; path?: string; ref?: string; limit?: number },
  ) =>
    request<AiSymbolsResponse>(
      `/ai/repos/${owner}/${repo}/symbols${qs({
        name: params.name,
        path: params.path,
        ref: params.ref,
        limit: params.limit,
      })}`,
    ),
};