import { request } from './_base.svelte';

export interface WorkItem {
  owner: string;
  repo: string;
  number: number;
  title: string;
}

export interface DashboardWork {
  assigned_issues: WorkItem[];
  requested_reviews: WorkItem[];
  failed_runs: WorkItem[];
}

export const dashboard = {
  work: (signal?: AbortSignal) => request<DashboardWork>('/users/me/work', { signal }),
};
