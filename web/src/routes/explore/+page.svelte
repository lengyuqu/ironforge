<script lang="ts">
  import { goto } from '$app/navigation';
  import { page } from '$app/state';
  import { toErrorMessage } from '$lib/utils/error';
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import LoadingState from '$lib/components/LoadingState.svelte';
  import EmptyState from '$lib/components/EmptyState.svelte';
  import { repos } from '$lib/api/client.svelte';
  import type { ExploreRepo } from '$lib/types/entities';
  import { createT, formatDate } from '$lib/i18n';
  import { createLatest } from '$lib/utils/latest';
  import { buildQueryHref, readPageParam } from '$lib/utils/urlQuery';

  const t = createT();
  const latest = createLatest();

  let repoList = $state<ExploreRepo[]>([]);
  let loading = $state(true);
  let error = $state('');
  let currentPage = $derived(readPageParam(page.url));
  let totalPages = $state(1);
  let totalCount = $state(0);
  const perPage = 24;

  $effect(() => {
    void loadPage(currentPage);
  });

  async function loadPage(p: number) {
    const isCurrent = latest.begin();
    loading = true;
    error = '';
    try {
      const result = await repos.explore(p, perPage, { signal: isCurrent.signal });
      if (!isCurrent()) return;
      repoList = result.data;
      totalPages = result.pagination?.total_pages ?? 1;
      totalCount = result.pagination?.total ?? 0;
      if (p > 1 && result.data.length === 0 && totalCount > 0) {
        void goto(buildQueryHref(page.url, { page: null }), {
          replaceState: true,
          keepFocus: true,
          noScroll: true,
        });
      }
    } catch (e) {
      if (!isCurrent()) return;
      error = toErrorMessage(e, t('common.unknown_error'));
    } finally {
      if (isCurrent()) {
        loading = false;
      }
    }
  }

  function changePage(next: number) {
    void goto(buildQueryHref(page.url, { page: next <= 1 ? null : next }), { keepFocus: true });
  }
</script>

<svelte:head>
  <title>{t('explore.title')} · IronForge</title>
</svelte:head>

<div class="page-container">
  <div class="page-header">
    <h1>{t('explore.title')}</h1>
    <p class="subtitle">{t('explore.subtitle', { count: totalCount })}</p>
  </div>

  {#if error}
    <ErrorBanner message={error} />
  {/if}

  {#if loading}
    <LoadingState />
  {:else if repoList.length === 0}
    <EmptyState title={t('explore.empty')} />
  {:else}
    <div class="repo-grid">
      {#each repoList as repo}
        <a href={`/${repo.owner_name}/${repo.name}`} class="repo-card surface">
          <div class="rc-icon">📂</div>
          <div class="rc-body">
            <div class="rc-name">{repo.owner_name}/{repo.name}</div>
            <div class="rc-desc">{repo.description || t('common.no_description')}</div>
            <div class="rc-meta">
              {repo.stars_count || 0} ⭐ · {t('common.updated', { date: formatDate(repo.updated_at) })}
            </div>
          </div>
        </a>
      {/each}
    </div>

    {#if totalPages > 1}
      <div class="pagination">
        <button
          class="btn-page surface"
          disabled={currentPage <= 1}
          onclick={() => changePage(currentPage - 1)}
        >← {t('explore.prev')}</button>
        <span class="page-info">{currentPage} / {totalPages}</span>
        <button
          class="btn-page surface"
          disabled={currentPage >= totalPages}
          onclick={() => changePage(currentPage + 1)}
        >{t('explore.next')} →</button>
      </div>
    {/if}
  {/if}
</div>

<style>

  h1 {
    margin-bottom: 4px;
  }

  .subtitle {
    font-size: 14px;
    color: var(--text-secondary);
  }

  .repo-grid {
    display: grid;
    grid-template-columns: repeat(3, 1fr);
    gap: 12px;
  }

  @media (max-width: 900px) {
    .repo-grid { grid-template-columns: repeat(2, 1fr); }
  }
  @media (max-width: 600px) {
    .repo-grid { grid-template-columns: 1fr; }
  }

  .repo-card {
    display: flex;
    gap: 12px;
    padding: 16px;
    text-decoration: none;
    color: var(--text-primary);
    transition: border-color 0.15s;
  }
  .repo-card:hover {
    border-color: var(--accent);
    text-decoration: none;
  }

  .rc-icon { font-size: 20px; flex-shrink: 0; }
  .rc-body { flex: 1; min-width: 0; }

  .rc-name {
    font-size: 14px;
    font-weight: 600;
    color: var(--accent);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .rc-desc {
    font-size: 12px;
    color: var(--text-secondary);
    margin-top: 4px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .rc-meta {
    font-size: 11px;
    color: var(--text-muted);
    margin-top: 8px;
  }

  .pagination {
    display: flex;
    align-items: center;
    justify-content: center;
    gap: 16px;
    margin-top: 32px;
  }

  .btn-page {
    padding: 6px 14px;
    color: var(--text-primary);
    font-size: 13px;
    cursor: pointer;
  }
  .btn-page:hover:not(:disabled) { background: var(--bg-hover); }
  .btn-page:disabled { opacity: 0.4; cursor: default; }

  .page-info {
    font-size: 13px;
    color: var(--text-muted);
  }
</style>
