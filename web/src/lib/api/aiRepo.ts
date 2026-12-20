import { qs, request } from './_base.svelte';

/** POST /ai/repos/{owner}/{name}/index — what both index passes wrote. */
export interface AiIndexReport {
  indexed_files: number;
  commit_sha: string;
  commit_id: number;
  definitions_written: number;
  pruned_commits: number;
}

/** GET /ai/repos/{owner}/{name}/summary */
export interface AiRepoSummary {
  full_name: string;
  description?: string | null;
  default_branch: string;
  stars_count: number;
  forks_count: number;
  created_at: string;
  updated_at: string;
}

export interface AiTreeEntry {
  path: string;
  /** blob | tree | symlink | submodule */
  type: string;
  size?: number | null;
  sha: string;
}

/** GET /ai/repos/{owner}/{name}/tree */
export interface AiIssueSummary {
  number: number;
  title: string;
  state: string;
  author_id: number;
  created_at: string;
}

export interface AiPrSummary {
  number: number;
  title: string;
  state: string;
  author_id: number;
  head_branch: string;
  base_branch: string;
  created_at: string;
}

export interface AiTreeResponse {
  ref: string;
  commit?: string | null;
  path: string;
  entries: AiTreeEntry[];
  truncated: boolean;
  next_cursor?: string | null;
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
  summary: (owner: string, repo: string) =>
    request<AiRepoSummary>(`/ai/repos/${owner}/${repo}/summary`),
  /** Open issues (or another state) in the shape an agent reads. */
  issues: (owner: string, repo: string, params: { state?: string; limit?: number } = {}) =>
    request<AiIssueSummary[]>(
      `/ai/repos/${owner}/${repo}/issues${qs({ state: params.state, limit: params.limit })}`,
    ),
  /** Open pull requests (or another state) in the shape an agent reads. */
  prs: (owner: string, repo: string, params: { state?: string; limit?: number } = {}) =>
    request<AiPrSummary[]>(
      `/ai/repos/${owner}/${repo}/prs${qs({ state: params.state, limit: params.limit })}`,
    ),
  /** One page of the file tree; `cursor` continues a truncated page. */
  tree: (
    owner: string,
    repo: string,
    params: { ref?: string; path?: string; depth?: number; limit?: number; cursor?: string } = {},
  ) =>
    request<AiTreeResponse>(
      `/ai/repos/${owner}/${repo}/tree${qs({
        ref: params.ref,
        path: params.path,
        depth: params.depth,
        limit: params.limit,
        cursor: params.cursor,
      })}`,
    ),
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
