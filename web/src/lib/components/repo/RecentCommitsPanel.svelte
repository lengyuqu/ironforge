<script lang="ts">
  // Recent commits panel — pure presentation: lists the latest commits with
  // links to the commit detail view.
  import { buildCommitHref, buildHistoryHref } from '$lib/utils/repoUrls';
  import { createT, formatDate } from '$lib/i18n';
  import type { RepoCommitEntry } from '$lib/types/entities';

  interface Props {
    owner: string;
    repo: string;
    ref: string;
    path?: string;
    commits: RepoCommitEntry[];
  }

  let { owner, repo, ref, path = '', commits }: Props = $props();

  const t = createT();
  const historyPath = $derived(path ? `${path.replace(/\/+$/, '')}/` : '');
</script>

<div class="gh-card commits-panel">
  <h3>{t('repo.browser.recent_commits')}</h3>
  {#each commits as commit (commit.sha)}
    <a href={buildCommitHref(owner, repo, ref, commit.sha)} class="commit-item">
      <div class="commit-msg truncate">{commit.message?.split('\n')[0]}</div>
      <div class="commit-meta">
        <span class="commit-author">{commit.author}</span>
        <span class="commit-date">{formatDate(commit.date)}</span>
        <code class="commit-sha">{commit.sha?.slice(0, 7)}</code>
      </div>
    </a>
  {/each}
  {#if commits.length}
    <a class="history-link" href={buildHistoryHref(owner, repo, ref, historyPath)}>{t('repo.browser.view_history')}</a>
  {/if}
</div>

<style>
  .commits-panel {
    padding: 16px;
  }

  h3 {
    margin-bottom: 12px;
  }

  .commit-item {
    display: block;
    padding: 8px 0;
    border-bottom: 1px solid var(--border-light);
    color: inherit;
    text-decoration: none;
  }
  .history-link {
    display: inline-block;
    margin-top: 8px;
    font-size: 13px;
  }

  .commit-msg {
    font-size: 13px;
    font-weight: 500;
    margin-bottom: 4px;
  }

  .commit-meta {
    display: flex;
    gap: 8px;
    font-size: 12px;
    color: var(--text-muted);
    align-items: center;
  }

  .commit-sha {
    font-size: 11px;
    background: var(--bg-tertiary);
    padding: 1px 6px;
    border-radius: 4px;
    color: var(--accent);
  }
</style>
