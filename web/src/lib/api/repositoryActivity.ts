import { qs, request, type RequestOptions } from './_base.svelte';

interface EventSubject {
  number?: number;
  title?: string;
}

export interface RepositoryEvent {
  id: number;
  type: string;
  created_at: string;
  envelope: { actor?: { username: string } | null } | null;
  payload: {
    issue?: EventSubject;
    pull_request?: EventSubject;
    release?: EventSubject & { tag_name?: string };
    branch?: string;
    ref?: string;
  } | null;
}

interface RepositoryEventPage {
  events: RepositoryEvent[];
  retention_days: number;
}

export const repositoryActivity = {
  list: (owner: string, repo: string, since: number, limit: number, types?: string, init?: RequestOptions) =>
    request<RepositoryEventPage>(`/repos/${owner}/${repo}/events${qs({ since, limit, types })}`, init),
};
