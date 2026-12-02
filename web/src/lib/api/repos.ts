import { request, qs, type PaginatedResponse, type RequestOptions } from './_base.svelte';
import type { DiffContent } from './pulls';
import { isCommitRef } from '$lib/utils/repoUrls';
import type {
  BlameResult,
  BlobContent,
  CombinedCommitStatus,
  CommitStatus,
  ExploreRepo,
  RepoCommitEntry,
  RepoInfo,
  RepoTreeEntry
} from '$lib/types/entities';

function encodeRepoPath(path: string): string {
  return path.split('/').map(encodeURIComponent).join('/');
}

interface FileOperationResponse {
  success: boolean;
  file_path: string;
  commit_sha: string;
}

export type CommitOperation = 'cherry-pick' | 'revert';

export interface CommitOperationInput {
  branch: string;
  expected_sha: string;
  mainline?: number;
  message?: string;
}

export interface CommitOperationResult {
  dry_run: false;
  branch: string;
  commit_sha: string;
}

export interface ApplyPatchInput {
  branch: string;
  expected_sha: string;
  patch: string;
  message?: string;
}

export type PatchChange = { path: string; status: 'added' | 'modified' | 'deleted' | 'type_changed' };

type PatchResult = {
  branch: string;
  tip_before: string;
  tree_sha: string;
  changes: PatchChange[];
  files_changed: number;
} & ({ dry_run: true } | { dry_run: false; commit_sha: string });

export type CommitDiff = DiffContent & {
  commit_sha: string;
  parent_sha: string | null;
  files_truncated: boolean;
};

type BranchRefResponse = string | { name: string; is_default?: boolean };
type TagRefResponse = string | { name: string };

function normalizeBranchRef(branch: BranchRefResponse): { name: string; is_default: boolean } {
  if (typeof branch === 'string') return { name: branch, is_default: false };
  return { name: branch.name, is_default: Boolean(branch.is_default) };
}

function normalizeTagRef(tag: TagRefResponse): { name: string } {
  if (typeof tag === 'string') return { name: tag };
  return { name: tag.name };
}

export interface Stargazer {
  id: number;
  user_id: number;
  repo_id: number;
  created_at: string;
  username: string | null;
}

export interface Watcher extends Stargazer {
  updated_at: string;
}

/** fork 端点返回 repository::Model JSON（无 owner_name，跳转需自行拼 owner） */
export interface RepoForkResult {
  id: number;
  owner_id: number;
  name: string;
  description: string | null;
  is_private: boolean;
  default_branch: string;
  fork_id: number | null;
  stars_count: number;
  forks_count: number;
  org_id: number | null;
  created_at: string;
  updated_at: string;
  deleted_at: string | null;
  origin_repo_id: number | null;
}

export interface ForkSummary {
  id: number;
  owner_id: number;
  owner_name: string | null;
  name: string;
  description: string | null;
  is_private: boolean;
  default_branch: string;
  stars_count: number;
  forks_count: number;
  created_at: string;
}

export interface RepoListEntry {
  id: number;
  name: string;
  description: string | null;
  is_private: boolean;
  stars_count: number;
  forks_count: number;
  created_at: string;
  updated_at: string;
}

export type RepositoryCollection = 'starred' | 'watching';

export type SavedRepository = Pick<RepoListEntry, 'id' | 'name' | 'description' | 'is_private' | 'created_at'> & {
  namespace: string;
};

export function hasBranchDeletionRoute(branch: string): boolean {
  // /branches/protection is the branch protection API, including its child routes.
  return branch !== 'protection' && !branch.startsWith('protection/')
    && branch.split('/').every((segment) => segment && segment !== '.' && segment !== '..');
}

function branchDeletionPath(owner: string, repo: string, branch: string): string {
  if (!hasBranchDeletionRoute(branch)) throw new Error('Branch has no deletion route');
  return `/repos/${encodeURIComponent(owner)}/${encodeURIComponent(repo)}/branches/${encodeRepoPath(branch)}`;
}

export interface ReferenceChange {
  name: string;
  sha: string;
  dry_run: boolean;
}

function writeReference(owner: string, repo: string, route: string, data: object, signal?: AbortSignal) {
  return request<ReferenceChange>(
    `/repos/${encodeURIComponent(owner)}/${encodeURIComponent(repo)}/refs/${route}`,
    { method: 'POST', body: JSON.stringify(data), signal },
  );
}

export const repos = {
  applyPatch: (owner: string, repo: string, input: ApplyPatchInput, dryRun: boolean, signal?: AbortSignal) =>
    request<PatchResult>(`/repos/${encodeURIComponent(owner)}/${encodeURIComponent(repo)}/commits/apply-patch`, {
      method: 'POST', body: JSON.stringify({ ...input, dry_run: dryRun }), signal,
    }),
  createReference: (owner: string, repo: string, kind: 'branch' | 'tag', name: string, source: string) =>
    writeReference(owner, repo, kind === 'branch' ? 'branches' : 'tags', { name, source }),
  renameBranch: (owner: string, repo: string, name: string, newName: string, expectedSha?: string) =>
    writeReference(owner, repo, 'branches/rename', {
      name, new_name: newName, expected_sha: expectedSha, dry_run: expectedSha === undefined,
    }),
  previewTagDeletion: (owner: string, repo: string, name: string, signal?: AbortSignal) =>
    writeReference(owner, repo, 'tags/delete', { name, dry_run: true }, signal),
  deleteTag: (owner: string, repo: string, name: string, expectedSha: string) =>
    writeReference(owner, repo, 'tags/delete', { name, expected_sha: expectedSha }),
  previewBranchDeletion: (owner: string, repo: string, branch: string, signal?: AbortSignal) =>
    request<{ dry_run: true; would_delete: { branch: string; sha: string } }>(
      `${branchDeletionPath(owner, repo, branch)}${qs({ dry_run: true })}`, { method: 'DELETE', signal },
    ),
  deleteBranch: (owner: string, repo: string, branch: string, expectedSha: string) => {
    if (!isCommitRef(expectedSha)) throw new Error('Expected a full branch commit ID');
    return request<{ deleted: true; branch: string; sha: string }>(
      `${branchDeletionPath(owner, repo, branch)}${qs({ expected_sha: expectedSha })}`, { method: 'DELETE' },
    );
  },
  saved: (collection: RepositoryCollection, options: { q?: string; page?: number; per_page?: number }, signal?: AbortSignal) =>
    request<PaginatedResponse<SavedRepository>>(`/users/me/repositories${qs({ collection, ...options })}`, { signal }),
  list: (owner: string, page?: number, perPage?: number) =>
    request<PaginatedResponse<RepoListEntry>>(
      `/repos/${owner}${qs({ page, per_page: perPage })}`
    ),
  explore: (page?: number, perPage?: number, init?: RequestOptions) =>
    request<PaginatedResponse<ExploreRepo>>(
      `/repos/explore${qs({ page, per_page: perPage })}`,
      init,
    ),
  get: (owner: string, name: string, options?: RequestOptions) =>
    request<RepoInfo>(`/repos/${owner}/${name}`, options),
  updateSettings: (owner: string, name: string, data: {
    expected_version: string;
    description?: string | null;
    is_private?: boolean;
    default_branch?: string;
  }) =>
    request<RepoInfo>(`/repos/${owner}/${name}`, { method: 'PATCH', body: JSON.stringify(data) }),
  create: (opts: {
    name: string;
    description?: string;
    is_private?: boolean;
    org?: string;
    auto_init?: boolean;
    default_branch?: string;
    gitignores?: string;
    license?: string;
    readme?: string;
    issue_labels?: string;
    /** Copy this repository's history into the new one (disables auto_init). */
    template_repo_id?: number;
  }) =>
    request<{ id: number; name: string }>('/repos', {
      method: 'POST',
      body: JSON.stringify(opts),
    }),
  /** Templates the caller may start from (public ones plus their own). */
  availableTemplates: () =>
    request<{
      data: { id: number; name: string; description: string | null; is_private: boolean }[];
    }>('/repos/templates/available'),
  /** Offer (or stop offering) this repository as a template. Owner/admin only. */
  setTemplate: (owner: string, repo: string, isTemplate: boolean) =>
    request<{ id: number; is_template: boolean }>(`/repos/${owner}/${repo}/template`, {
      method: 'PUT',
      body: JSON.stringify({ is_template: isTemplate }),
    }),
  templates: {
    gitignores: () => request<{ data: { key: string; name: string; description: string }[] }>('/repos/templates/gitignores'),
    licenses: () => request<{ data: { key: string; name: string; description: string }[] }>('/repos/templates/licenses'),
    readmes: () => request<{ data: { key: string; name: string; description: string }[] }>('/repos/templates/readmes'),
    labels: () => request<{ data: { key: string; name: string; description: string }[] }>('/repos/templates/labels'),
  },
  tree: (owner: string, repo: string, ref?: string, path?: string) => {
    return request<{ entries: RepoTreeEntry[] }>(`/repos/${owner}/${repo}/tree${qs({ ref, path })}`);
  },
  blob: (owner: string, repo: string, path: string, ref?: string, options?: RequestOptions) => {
    return request<BlobContent>(`/repos/${owner}/${repo}/blob/${encodeRepoPath(path)}${qs({ ref })}`, options);
  },
  blame: (owner: string, repo: string, path: string, ref?: string) => {
    return request<BlameResult>(`/repos/${owner}/${repo}/blame/${encodeRepoPath(path)}${qs({ ref })}`);
  },
  saveContent: (
    owner: string,
    repo: string,
    path: string,
    data: { branch?: string; content: string; message: string; sha?: string }
  ) =>
    request<FileOperationResponse>(`/repos/${owner}/${repo}/contents/${encodeRepoPath(path)}`, {
      method: 'POST',
      body: JSON.stringify(data),
    }),
  deleteContent: (
    owner: string,
    repo: string,
    path: string,
    data: { branch?: string; message: string; sha: string }
  ) =>
    request<FileOperationResponse>(`/repos/${owner}/${repo}/contents/${encodeRepoPath(path)}${qs({
      branch: data.branch,
      message: data.message,
      sha: data.sha,
    })}`, {
      method: 'DELETE',
    }),
  log: (owner: string, repo: string, ref?: string, path?: string,
    { limit, offset, signal, cache }: { limit?: number; offset?: number; signal?: AbortSignal; cache?: RequestCache } = {}) => {
    return request<{ commits: RepoCommitEntry[]; commit_sha?: string | null; has_more?: boolean }>(
      `/repos/${owner}/${repo}/log${qs({ ref, path, limit, offset })}`, { signal, cache },
    );
  },
  commitOperation: (owner: string, repo: string, sha: string, operation: CommitOperation,
    data: CommitOperationInput & { dry_run: boolean }, options?: RequestOptions) =>
    request<CommitOperationResult | { dry_run: true }>(
      `/repos/${owner}/${repo}/commits/${encodeURIComponent(sha)}/${operation}`,
      { ...options, method: 'POST', body: JSON.stringify(data) },
    ),
  branches: (owner: string, repo: string, options?: RequestOptions) =>
    request<BranchRefResponse[]>(`/repos/${owner}/${repo}/branches`, options).then((branches) => branches.map(normalizeBranchRef)),
  tags: (owner: string, repo: string, options?: RequestOptions) =>
    request<TagRefResponse[]>(`/repos/${owner}/${repo}/tags`, options).then((tags) => tags.map(normalizeTagRef)),
  commitSignature: (owner: string, repo: string, sha: string) =>
    request<{ verified: boolean; signer_key: string | null; signer_name: string | null; signer_email: string | null; status: string }>(`/repos/${owner}/${repo}/commits/${sha}/signature`),
  commitDiff: (owner: string, repo: string, sha: string, parent?: number, signal?: AbortSignal) =>
    request<CommitDiff>(`/repos/${owner}/${repo}/commits/${encodeURIComponent(sha)}/diff${qs({ parent })}`, { signal }),
  star: (owner: string, repo: string) =>
    request<{ starred: boolean }>(`/repos/${owner}/${repo}/star`, { method: 'PUT' }),
  starred: (owner: string, repo: string) =>
    request<{ starred: boolean }>(`/repos/${owner}/${repo}/starred`, { method: 'GET' }),
  unstar: async (owner: string, repo: string) => {
    const status = await repos.starred(owner, repo);
    if (!status.starred) return { starred: false };
    return repos.star(owner, repo);
  },
  stargazers: (owner: string, repo: string, page?: number, perPage?: number, options?: RequestOptions) =>
    request<PaginatedResponse<Stargazer>>(`/repos/${owner}/${repo}/stargazers${qs({ page, per_page: perPage })}`, options),
  watchers: (owner: string, repo: string, page?: number, perPage?: number, options?: RequestOptions) =>
    request<PaginatedResponse<Watcher>>(`/repos/${owner}/${repo}/watchers${qs({ page, per_page: perPage })}`, options),
  watch: (owner: string, repo: string, state: string) =>
    request<{ watch_state: string }>(`/repos/${owner}/${repo}/watch`, { method: 'PUT', body: JSON.stringify({ state }) }),
  watchStatus: (owner: string, repo: string) =>
    request<{ watch_state: 'not_watching' | 'watching' | 'ignoring' }>(`/repos/${owner}/${repo}/watch`, { method: 'GET' }),
  unwatch: (owner: string, repo: string) =>
    request<{ watch_state: string }>(`/repos/${owner}/${repo}/watch`, { method: 'DELETE' }),
  delete: (owner: string, repo: string) =>
    request<{ deleted: boolean }>(`/repos/${owner}/${repo}`, { method: 'DELETE' }),
  fork: (owner: string, repo: string) =>
    request<RepoForkResult>(`/repos/${owner}/${repo}/fork`, { method: 'POST' }),
  forks: (owner: string, repo: string, page?: number, perPage?: number, options?: RequestOptions) =>
    request<PaginatedResponse<ForkSummary>>(`/repos/${owner}/${repo}/forks${qs({ page, per_page: perPage })}`, options),
  transfer: (owner: string, repo: string, newOwner: string) =>
    request<RepoInfo>(`/repos/${owner}/${repo}/transfer`, { method: 'POST', body: JSON.stringify({ new_owner: newOwner }) }),
  createCommitStatus: (owner: string, repo: string, sha: string, data: { state: string; context: string; description?: string; target_url?: string }) =>
    request<CommitStatus>(`/repos/${owner}/${repo}/statuses/${sha}`, {
      method: 'POST',
      body: JSON.stringify(data),
    }),
  listCommitStatuses: (owner: string, repo: string, sha: string) =>
    request<CommitStatus[]>(`/repos/${owner}/${repo}/commits/${sha}/statuses`),
  getCombinedStatus: (owner: string, repo: string, sha: string) =>
    request<CombinedCommitStatus>(`/repos/${owner}/${repo}/commits/${sha}/status`),
};
