import { getContext, setContext } from 'svelte';
import type { RepoInfo } from '$lib/types/entities';

export interface RepoContext {
  readonly repoInfoFailed?: boolean;
  readonly repoInfo: RepoInfo | null;
  readonly stargazersVersion: number;
  readonly watchersVersion: number;
  refresh: () => Promise<void>;
  setRepoInfo: (info: RepoInfo | null) => void;
  onStarChange: () => void;
  onWatchChange: () => void;
}

const REPO_CONTEXT_KEY = Symbol('ironforge-repo-context');

export function setRepoContext(ctx: RepoContext): RepoContext {
  return setContext(REPO_CONTEXT_KEY, ctx);
}

export function getRepoContext(): RepoContext | undefined {
  return getContext<RepoContext | undefined>(REPO_CONTEXT_KEY);
}
