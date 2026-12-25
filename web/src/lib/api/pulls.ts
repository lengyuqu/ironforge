import { downloadApiFile, request, qs, type PaginatedResponse } from './_base.svelte';
import type { PullRequest, RepoCommitEntry, ReviewComment, PrTimelineEvent, RequestedReviewer, PrReview } from '$lib/types/entities';

export type DiffLine = {
  kind: 'meta' | 'context' | 'addition' | 'deletion';
  content: string;
  old_line: number | null;
  new_line: number | null;
};

export type FileDiff = {
  path: string;
  status: string;
  additions: number;
  deletions: number;
  patch: string | null;
  lines: DiffLine[];
  patch_omitted?: boolean;
};

export type DiffContent = {
  files_changed: FileDiff[];
  stats: { total_additions: number; total_deletions: number; files_changed: number };
};

export type PrDiff = DiffContent & {
  base_branch: string;
  head_branch: string;
};

export type BranchComparison = {
  base_sha: string;
  head_sha: string;
  commits: { sha: string; title: string }[];
  commits_truncated: boolean;
  diff: PrDiff;
  existing_open_pull_requests: number[];
};

export type PullCommitsPage = {
  base_sha: string;
  head_sha: string;
  commits: RepoCommitEntry[];
  next_offset: number | null;
};

export type MergeQueueEntry = {
  id: number;
  position: number;
  pr_id: number;
  pr_number: number;
  title: string;
  strategy: string;
  status: 'queued' | 'running';
  enqueued_by_id: number;
  created_at: string;
};

/** rg-core pull_request::MergeResult */
export interface MergeResult {
  merge_commit_sha: string;
  strategy: string;
}

/** rg-core pull_request::AutoMergeOutcome */
export interface AutoMergeOutcome {
  /** disabled / pending / merged */
  status: 'disabled' | 'pending' | 'merged';
  reason?: string;
  merge?: MergeResult;
}


/** One failed CI job inside the AI context, with the registry's summary. */
export interface AiContextFailedJob {
  id: number;
  name: string;
  status: string;
  failure_summary?: string | null;
  origin: string;
}

/** GET /ai/repos/{owner}/{name}/pulls/{number}/context */
export interface AiPrContext {
  pull_request: {
    number: number;
    state: string;
    is_draft: boolean;
    base_branch: string;
    head_branch: string;
    head_sha?: string | null;
    author_id: number;
    title: string;
    title_origin: string;
  };
  diff_url: string;
  not_evaluated: string[];
  consistency: string;
  ci?: {
    pipeline: { id: number; status: string; commit_sha: string; ref_name: string } | null;
    note?: string;
    jobs_total?: number;
    failed_jobs_total?: number;
    failed_jobs?: AiContextFailedJob[];
  };
  unresolved_comments?: unknown[];
  resolved_comments?: unknown[];
  changed_files?: unknown[];
  description?: string;
  reviews?: unknown[];
  counts: {
    unresolved_comments: number;
    resolved_comments: number;
    reviews: number;
    changed_files: number;
  };
  diff_stats?: unknown;
  /** Sections the budget cut, named. */
  truncated: string[];
  budget: { requested_tokens: number; estimated_tokens_used: number };
}
/** One gate of the merge-readiness answer (rg-core merge_gates::Gate). */
/**
 * One gate's verdict. The server serialises `GateResult` with
 * `rename_all = "SCREAMING_SNAKE_CASE"`, so these are the exact strings on the
 * wire — comparing against lowercase ones silently matched nothing.
 */
export type GateResult = 'PASS' | 'FAIL' | 'WARN' | 'NOT_APPLICABLE' | 'UNKNOWN';

export interface ReadinessGate {
  /** Family: state, branches, signed_commits, reviews, status_checks. */
  gate: string;
  /** Stable machine code, e.g. REQUIRED_APPROVALS_MISSING. */
  code: string;
  result: GateResult;
  detail?: string | null;
  observed?: Record<string, unknown>;
}

export interface ReadinessBranch {
  ref: string;
  sha?: string | null;
  /** present / deleted / unreadable. */
  state: string;
  stored_sha?: string | null;
}

export interface ReadinessAction {
  method: string;
  path: string;
  effect: string;
  requires?: string | null;
  if?: string[];
}

/** GET /pulls/{number}/merge-readiness */
export interface MergeReadiness {
  number: number;
  as_of: string;
  consistency: string;
  strategy: string;
  state: string;
  head: ReadinessBranch;
  base: ReadinessBranch;
  merge_base_sha?: string | null;
  merge: {
    state: string;
    head_contains_base?: boolean | null;
    conflicts?: { files?: { path: string; blocks?: number }[] } | null;
  };
  branch_protection: {
    protected?: boolean | null;
    blocked?: boolean;
    blockers?: number;
    warnings?: number;
  };
  gates: ReadinessGate[];
  unavailable: { code: string; detail: string }[];
  required_checks?: unknown;
  /** true = ready, false = blocked, null = something could not be judged. */
  ready: boolean | null;
  ready_reason: string[];
  actions: ReadinessAction[];
  not_evaluated: string[];
}

/** POST /pulls/{number}/update-branch */
export interface UpdateBranchOutcome {
  /** updated / already_up_to_date / dry_run. */
  status?: string;
  head_sha?: string | null;
  base_sha?: string | null;
  message?: string;
}
export const pulls = {
  downloadExport: (owner: string, repo: string, number: number) =>
    downloadApiFile(`/repos/${encodeURIComponent(owner)}/${encodeURIComponent(repo)}/pulls/${number}/export`, `${repo}-pr-${number}.json`),
  template: (owner: string, repo: string) =>
    request<{ content: string; file_name: string } | undefined>(`/repos/${owner}/${repo}/pull_request_template`),
  list: (owner: string, repo: string, state?: string, page?: number, perPage?: number) => {
    return request<PaginatedResponse<PullRequest>>(`/repos/${owner}/${repo}/pulls${qs({ state, page, per_page: perPage })}`);
  },
  get: (owner: string, repo: string, number: number) =>
    request<PullRequest>(`/repos/${owner}/${repo}/pulls/${number}`),
  create: (owner: string, repo: string, data: { title: string; body?: string; head_branch: string; base_branch: string; draft?: boolean; milestone_id?: number }) =>
    request<PullRequest>(`/repos/${owner}/${repo}/pulls`, {
      method: 'POST',
      body: JSON.stringify({
        title: data.title,
        body: data.body,
        head: data.head_branch,
        base: data.base_branch,
        draft: data.draft ?? false,
        ...(data.milestone_id !== undefined ? { milestone_id: data.milestone_id } : {}),
      }),
    }),
  update: (owner: string, repo: string, number: number, data: { title?: string; body?: string; state?: string; draft?: boolean; milestone_id?: number | null }) =>
    request<PullRequest>(`/repos/${owner}/${repo}/pulls/${number}`, {
      method: 'PATCH',
      body: JSON.stringify(data),
    }),
  diff: (owner: string, repo: string, number: number, signal?: AbortSignal) =>
    request<PrDiff>(`/repos/${owner}/${repo}/pulls/${number}/diff`, { signal }),
  commits: (owner: string, repo: string, number: number, options: { offset: number; limit: number; snapshot?: string }, signal?: AbortSignal) =>
    request<PullCommitsPage>(`/repos/${owner}/${repo}/pulls/${number}/commits${qs(options)}`, { signal, cache: 'no-store' }),
  compare: (owner: string, repo: string, base: string, head: string, signal?: AbortSignal) =>
    request<BranchComparison>(`/repos/${owner}/${repo}/pulls/compare${qs({ base, head })}`, { signal }),
  merge: (owner: string, repo: string, number: number, strategy: string) =>
    request<MergeResult>(`/repos/${owner}/${repo}/pulls/${number}/merge`, {
      method: 'POST',
      body: JSON.stringify({ strategy }),
    }),
  enableAutoMerge: (owner: string, repo: string, number: number, strategy: string) =>
    request<AutoMergeOutcome>(
      `/repos/${owner}/${repo}/pulls/${number}/auto-merge`,
      { method: 'PUT', body: JSON.stringify({ strategy }) },
    ),
  disableAutoMerge: (owner: string, repo: string, number: number) =>
    request<PullRequest>(`/repos/${owner}/${repo}/pulls/${number}/auto-merge`, { method: 'DELETE' }),
  mergeQueue: (owner: string, repo: string) =>
    request<MergeQueueEntry[]>(`/repos/${owner}/${repo}/merge-queue`),
  enqueueMerge: (owner: string, repo: string, number: number, strategy: string) =>
    request<{ entry: unknown; process: unknown }>(`/repos/${owner}/${repo}/pulls/${number}/merge-queue`, {
      method: 'PUT',
      body: JSON.stringify({ strategy }),
    }),
  cancelQueuedMerge: (owner: string, repo: string, number: number) =>
    request<void>(`/repos/${owner}/${repo}/pulls/${number}/merge-queue`, { method: 'DELETE' }),
  mergeReadiness: (owner: string, repo: string, number: number, strategy = 'merge') =>
    request<MergeReadiness>(
      `/repos/${owner}/${repo}/pulls/${number}/merge-readiness${qs({ strategy })}`,
    ),
  /** What an agent needs to pick this pull request up, cut to a token budget. */
  aiContext: (owner: string, repo: string, number: number, budgetTokens?: number) =>
    request<AiPrContext>(
      `/ai/repos/${owner}/${repo}/pulls/${number}/context${qs({ budget: budgetTokens })}`,
    ),
  updateBranch: (owner: string, repo: string, number: number, expectedHeadSha: string) =>
    request<UpdateBranchOutcome>(`/repos/${owner}/${repo}/pulls/${number}/update-branch`, {
      method: 'POST',
      body: JSON.stringify({ expected_head_sha: expectedHeadSha }),
    }),
};

export const reviews = {
  list: (owner: string, repo: string, number: number) =>
    request<PrReview[]>(`/repos/${owner}/${repo}/pulls/${number}/reviews`),
  submit: (owner: string, repo: string, number: number, body: string, verdict: string) =>
    request<PrReview>(`/repos/${owner}/${repo}/pulls/${number}/reviews`, {
      method: 'POST',
      body: JSON.stringify({ body, action: verdict }),
    }),
  dismiss: (owner: string, repo: string, number: number, reviewId: number, message: string) =>
    request<PrReview>(`/repos/${owner}/${repo}/pulls/${number}/reviews/${reviewId}/dismiss`, {
      method: 'POST',
      body: JSON.stringify({ message }),
    }),
  comments: (owner: string, repo: string, number: number) =>
    request<ReviewComment[]>(`/repos/${owner}/${repo}/pulls/${number}/comments`),
  timeline: (owner: string, repo: string, number: number) =>
    request<PrTimelineEvent[]>(`/repos/${owner}/${repo}/pulls/${number}/timeline`),
  addComment: (owner: string, repo: string, number: number, data: {
    body: string;
    path: string;
    line?: number;
    start_line?: number;
    side?: 'LEFT' | 'RIGHT';
    start_side?: 'LEFT' | 'RIGHT';
    review_id?: number;
    commit_id?: string;
    reply_to_id?: number;
    suggestion?: string;
  }) =>
    request<ReviewComment>(`/repos/${owner}/${repo}/pulls/${number}/comments`, {
      method: 'POST',
      body: JSON.stringify(data),
    }),
  setThreadResolved: (owner: string, repo: string, number: number, commentId: number, resolved: boolean) =>
    request<ReviewComment>(`/repos/${owner}/${repo}/pulls/${number}/comments/${commentId}/resolution`, {
      method: 'PATCH',
      body: JSON.stringify({ resolved }),
    }),
  applySuggestion: (owner: string, repo: string, number: number, commentId: number) =>
    request<{ comment: ReviewComment; commit_sha: string }>(`/repos/${owner}/${repo}/pulls/${number}/comments/${commentId}/suggestion/apply`, {
      method: 'POST',
    }),
  applySuggestions: (owner: string, repo: string, number: number, commentIds: number[]) =>
    request<{ comments: ReviewComment[]; commit_sha: string }>(`/repos/${owner}/${repo}/pulls/${number}/suggestions/apply`, {
      method: 'POST',
      body: JSON.stringify({ comment_ids: commentIds }),
    }),
  requestedReviewers: (owner: string, repo: string, number: number) =>
    request<RequestedReviewer[]>(
      `/repos/${owner}/${repo}/pulls/${number}/reviewers`,
    ),
  requestReviewer: (owner: string, repo: string, number: number, username: string) =>
    request<{ id: number; reviewer_id: number; username: string; requested_by_id: number; created_at: string }>(
      `/repos/${owner}/${repo}/pulls/${number}/reviewers`,
      { method: 'POST', body: JSON.stringify({ username }) },
    ),
  removeRequestedReviewer: (owner: string, repo: string, number: number, username: string) =>
    request<void>(`/repos/${owner}/${repo}/pulls/${number}/reviewers/${encodeURIComponent(username)}`, {
      method: 'DELETE',
    }),
};
