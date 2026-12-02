import { request, qs, type PaginatedResponse } from './_base.svelte';
import type { Issue, IssueComment, Label } from '$lib/types/entities';

/** Raw wire shape of IssueResponse before labels normalisation. */
type IssueResponse = Omit<Issue, 'labels'> & { labels?: string | string[] | null };

function parseIssueLabels(labels: string | string[] | undefined | null): string[] {
  if (Array.isArray(labels)) {
    return labels;
  }

  if (!labels || typeof labels !== 'string') {
    return [];
  }

  try {
    const parsed = JSON.parse(labels);
    if (Array.isArray(parsed)) {
      return parsed.filter((value) => typeof value === 'string');
    }
  } catch {
    // Older rows may contain comma-separated label names.
  }

  return labels
    .split(',')
    .map((item) => item.trim())
    .filter(Boolean);
}

function normalizeIssue<T extends { labels?: string | string[] | null }>(issue: T): Omit<T, 'labels'> & { labels: string[] } {
  return {
    ...issue,
    labels: parseIssueLabels(issue.labels),
  };
}

export type IssueTemplate = {
  name: string;
  title: string;
  about: string;
  labels: string[];
  assignees: string[];
  ref: string;
  content: string;
  file_name: string;
  form?: IssueForm;
};

export type IssueForm = {
  version: string;
  fields: IssueFormField[];
};

export type IssueFormField = {
  id: string;
  type: 'markdown' | 'input' | 'textarea' | 'dropdown' | 'checkboxes';
  label: string;
  description: string;
  placeholder: string;
  value: string;
  required: boolean;
  is_number: boolean;
  render: string;
  hide_label: boolean;
  show_on_form: boolean;
  multiple: boolean;
  options: { label: string; required: boolean; show_on_form: boolean }[];
  default: number | null;
};

export type IssueFormAnswers = Record<string, string | number[]>;

type IssueDraftMetadata = {
  title: string;
  labels?: string[];
  assignees?: string[];
  milestone_id?: number;
};

type IssueFormSubmission = { file_name: string; version: string; answers: IssueFormAnswers };
type IssueDraft = IssueDraftMetadata & (
  { body?: string } |
  { issue_form: IssueFormSubmission }
);

function createIssue(owner: string, repo: string, draft: IssueDraft): Promise<Issue> {
  return request<IssueResponse>(`/repos/${owner}/${repo}/issues`, {
    method: 'POST',
    body: JSON.stringify(draft),
  }).then(normalizeIssue);
}

export type IssueConfig = {
  blank_issues_enabled: boolean;
  contact_links: Array<{ name: string; url: string; about: string }>;
};

export type IssueSort = 'newest' | 'oldest' | 'recently_updated' | 'least_recently_updated';

export const issues = {
  templates: (owner: string, repo: string, signal?: AbortSignal) =>
    request<IssueTemplate[]>(`/repos/${owner}/${repo}/issue_templates`, { signal }),
  templateConfig: (owner: string, repo: string, signal?: AbortSignal) =>
    request<IssueConfig>(`/repos/${owner}/${repo}/issue_config`, { signal }),
  validateTemplateConfig: (owner: string, repo: string, signal?: AbortSignal) =>
    request<{ valid: boolean; message: string }>(`/repos/${owner}/${repo}/issue_config/validate`, { signal }),
  list: (owner: string, repo: string, state?: string, page?: number, perPage?: number, labels?: string,
    assignee?: string, milestone?: string, labelId?: string, { q, sort, signal }: { q?: string; sort?: IssueSort; signal?: AbortSignal } = {}) => {
    const query = qs({ state, page, per_page: perPage, labels, assignee, milestone, label_id: labelId, q, sort });
    return request<PaginatedResponse<IssueResponse>>(`/repos/${owner}/${repo}/issues${query}`, { signal })
      .then((response) => ({
        ...response,
        data: response.data.map(normalizeIssue),
      }));
  },
  get: (owner: string, repo: string, number: number): Promise<Issue> =>
    request<IssueResponse>(`/repos/${owner}/${repo}/issues/${number}`).then(normalizeIssue),
  create: (owner: string, repo: string, title: string, body?: string, labels?: string[], assignees?: string[], milestoneId?: number): Promise<Issue> =>
    createIssue(owner, repo, { title, body, labels, assignees, milestone_id: milestoneId }),
  createFromForm: (owner: string, repo: string, draft: IssueDraftMetadata & {
    issue_form: IssueFormSubmission;
  }) => createIssue(owner, repo, draft),
  update: (owner: string, repo: string, number: number, data: Record<string, unknown>): Promise<Issue> =>
    request<IssueResponse>(`/repos/${owner}/${repo}/issues/${number}`, {
      method: 'PATCH',
      body: JSON.stringify(data),
    }).then(normalizeIssue),
  comments: (owner: string, repo: string, number: number) =>
    request<IssueComment[]>(`/repos/${owner}/${repo}/issues/${number}/comments`),
  labels: (owner: string, repo: string, number: number) =>
    request<Label[]>(`/repos/${owner}/${repo}/issues/${number}/labels`),
  addComment: (owner: string, repo: string, number: number, body: string) =>
    request<IssueComment>(`/repos/${owner}/${repo}/issues/${number}/comments`, {
      method: 'POST',
      body: JSON.stringify({ body }),
    }),
  listReactions: (owner: string, repo: string, issueNumber: number) =>
    request<ReactionSummary[]>(`/repos/${owner}/${repo}/issues/${issueNumber}/reactions`),
  addReaction: (owner: string, repo: string, issueNumber: number, content: string) =>
    request<ReactionSummary[]>(`/repos/${owner}/${repo}/issues/${issueNumber}/reactions`, {
      method: 'POST',
      body: JSON.stringify({ content }),
    }),
  removeReaction: (owner: string, repo: string, issueNumber: number, content: string) =>
    request<ReactionSummary[]>(`/repos/${owner}/${repo}/issues/${issueNumber}/reactions`, {
      method: 'DELETE',
      body: JSON.stringify({ content }),
    }),
  listCommentReactions: (owner: string, repo: string, commentId: number) =>
    request<ReactionSummary[]>(`/repos/${owner}/${repo}/issues/comments/${commentId}/reactions`),
  addCommentReaction: (owner: string, repo: string, commentId: number, content: string) =>
    request<ReactionSummary[]>(`/repos/${owner}/${repo}/issues/comments/${commentId}/reactions`, {
      method: 'POST',
      body: JSON.stringify({ content }),
    }),
  removeCommentReaction: (owner: string, repo: string, commentId: number, content: string) =>
    request<ReactionSummary[]>(`/repos/${owner}/${repo}/issues/comments/${commentId}/reactions`, {
      method: 'DELETE',
      body: JSON.stringify({ content }),
    }),
  listAssignees: (owner: string, repo: string, number: number) =>
    request<{ assignees: string[] }>(`/repos/${owner}/${repo}/issues/${number}/assignees`),
  setAssignees: (owner: string, repo: string, number: number, assignees: string[]) =>
    request<{ assignees: string[] }>(`/repos/${owner}/${repo}/issues/${number}/assignees`, {
      method: 'PUT',
      body: JSON.stringify({ assignees }),
    }),
};

export type ReactionSummary = {
  content: string;
  count: number;
  reacted_by_me: boolean;
};
