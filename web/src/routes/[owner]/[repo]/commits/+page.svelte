<script lang="ts">
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import LoadingState from '$lib/components/LoadingState.svelte';
  import EmptyState from '$lib/components/EmptyState.svelte';
  import { repos } from '$lib/api/client.svelte';
  import type { RepoCommitEntry } from '$lib/types/entities';
  import { toErrorMessage } from '$lib/utils/error';
  import { createT, formatDate } from '$lib/i18n';
  import { createLatest } from '$lib/utils/latest';
  import { page } from '$app/state';
  import { buildBlobHref, buildHistoryHref, buildTreeHref, isCommitRef } from '$lib/utils/repoUrls';
  import { buildQueryHref, readPageParam } from '$lib/utils/urlQuery';

  const t = createT();
  const latest = createLatest();
  const PER_PAGE = 50;

  let owner = $derived(page.params.owner!);
  let repo = $derived(page.params.repo!);
  // Optional filters from the URL: ?ref=<branch|tag|sha>&path=<file or directory>.
  // Without a ref the server resolves HEAD (the default branch).
  let refName = $derived(page.url.searchParams.get('ref') || '');
  const pathParam = $derived(page.url.searchParams.get('path') ?? '');
  const filterPath = $derived(pathParam.replace(/\/+$/, ''));
  const snapshotParam = $derived(page.url.searchParams.get('at') ?? '');
  const snapshot = $derived(isCommitRef(snapshotParam) ? snapshotParam : '');
  const pathHref = $derived(pathParam.endsWith('/')
    ? buildTreeHref(owner, repo, snapshot || refName, filterPath)
    : buildBlobHref(owner, repo, snapshot || refName, filterPath));
  const requestedPage = $derived(readPageParam(page.url));
  const currentPage = $derived(Number.isSafeInteger((requestedPage - 1) * PER_PAGE) ? requestedPage : 1);

  let commits = $state<RepoCommitEntry[]>([]);
  let commitSha = $state<string | null>(null);
  let hasMore = $state(false);
  let loading = $state(true);
  let error = $state('');

  $effect(() => {
    void loadHistory();
    return () => latest.invalidate();
  });

  async function loadHistory() {
    const isCurrent = latest.begin();
    loading = true;
    error = '';
    try {
      const result = await repos.log(owner, repo, snapshot || refName || undefined, filterPath || undefined, {
        limit: PER_PAGE,
        offset: (currentPage - 1) * PER_PAGE,
        signal: isCurrent.signal,
      });
      if (!isCurrent()) return;
      if (!Array.isArray(result?.commits)) {
        error = t('errors.invalid_response');
        return;
      }
      commits = result.commits;
      commitSha = result.commit_sha ?? null;
      hasMore = Boolean(result.has_more);
    } catch (e) {
      if (isCurrent()) error = toErrorMessage(e, t('errors.load_failed'));
    } finally {
      if (isCurrent()) loading = false;
    }
  }

  function historyHref(next: number): string {
    return buildQueryHref(page.url, { page: next === 1 ? null : next, at: commitSha });
  }
</script>

<svelte:head>
  <title>{owner}/{repo} · {t('repo.tabs.commits')} · IronForge</title>
</svelte:head>

{#if filterPath}
  <h1>{t('repo.commits_path_title', { path: filterPath })}</h1>
  <p class="filter-links">
    <a href={pathHref}>{filterPath}</a>
    <span aria-hidden="true">·</span>
    <a href={buildHistoryHref(owner, repo, refName, '')}>{t('repo.commits_clear_filter')}</a>
  </p>
{:else}
  <h1>{t('repo.tabs.commits')}</h1>
{/if}

{#if error}
  <ErrorBanner message={error}>
    <button type="button" class="btn btn-sm" onclick={loadHistory}>{t('common.retry')}</button>
  </ErrorBanner>
{:else if loading}
  <LoadingState />
{:else if commits.length === 0}
  <EmptyState title={t(currentPage > 1 ? 'repo.history.empty_page' : filterPath ? 'repo.commits_path_empty' : 'repo.commits_empty')} />
{:else}
  <div class="commits-list">
    {#each commits as commit (commit.sha)}
      <div class="commit-item">
        <div class="commit-icon">📝</div>
        <div class="commit-body">
          <div class="commit-message">
            <a href={`/${owner}/${repo}/commits/${commit.sha}`}>{commit.message}</a>
          </div>
          <div class="commit-meta">
            <span class="commit-author">{commit.author}</span>
            <span class="commit-date">{formatDate(commit.date)}</span>
            <span class="commit-sha">{commit.sha.substring(0, 7)}</span>
          </div>
        </div>
      </div>
    {/each}
  </div>
{/if}

{#if !loading && !error && (currentPage > 1 || hasMore || snapshot)}
  <nav class="history-pages" aria-label={t('repo.history.pagination')}>
    {#if snapshot || currentPage > 1}
      <a href={buildQueryHref(page.url, { page: null, at: null })}>{t('repo.history.latest')}</a>
    {/if}
    {#if currentPage > 1}
      <a class="btn-outline btn-sm" rel="prev" href={historyHref(currentPage - 1)}>{t('common.previous')}</a>
    {/if}
    <span aria-current="page">{t('repo.history.page', { number: currentPage })}</span>
    {#if hasMore && commitSha}
      <a class="btn-outline btn-sm" rel="next" href={historyHref(currentPage + 1)}>{t('common.next')}</a>
    {/if}
  </nav>
{/if}

<style>
  h1 {
    margin-bottom: 16px;
  }

  .filter-links {
    display: flex;
    gap: 8px;
    margin: -8px 0 16px;
    font-size: 13px;
    color: var(--text-secondary);
  }

  .commits-list {
    display: flex;
    flex-direction: column;
    gap: 8px;
  }

  .commit-item {
    display: flex;
    gap: 12px;
    padding: 12px 16px;
    border: 1px solid var(--border);
    border-radius: 6px;
    transition: border-color 0.15s;
  }

  .commit-item:hover {
    border-color: var(--green);
  }

  .commit-icon {
    font-size: 24px;
    flex-shrink: 0;
  }

  .commit-body {
    flex: 1;
    min-width: 0;
  }

  .commit-message {
    font-weight: 500;
    margin-bottom: 4px;
  }

  .commit-message a {
    color: inherit;
    text-decoration: none;
  }

  .commit-message a:hover {
    color: var(--green);
  }

  .commit-meta {
    display: flex;
    gap: 12px;
    font-size: 13px;
    color: var(--text-secondary);
  }

  .commit-sha {
    font-family: monospace;
    background: var(--bg-secondary);
    padding: 2px 6px;
    border-radius: 3px;
    font-size: 12px;
  }

  .history-pages {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: flex-end;
    gap: 8px;
    margin-top: 16px;
    font-size: 13px;
  }
</style>
