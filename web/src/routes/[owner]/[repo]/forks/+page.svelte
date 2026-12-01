<script lang="ts">
  import { goto } from '$app/navigation';
  import { page } from '$app/state';
  import { repos } from '$lib/api/client.svelte';
  import type { ForkSummary } from '$lib/api/repos';
  import EmptyState from '$lib/components/EmptyState.svelte';
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import LoadingState from '$lib/components/LoadingState.svelte';
  import Pagination from '$lib/components/Pagination.svelte';
  import { createT, formatDateTime } from '$lib/i18n';
  import { getUser, isAuthReady } from '$lib/stores/auth.svelte';
  import { toErrorMessage } from '$lib/utils/error';
  import { createLatest } from '$lib/utils/latest';
  import { buildQueryHref, readPageParam } from '$lib/utils/urlQuery';

  const t = createT();
  const latest = createLatest();
  const perPage = 20;
  const request = $derived({
    owner: page.params.owner!,
    repo: page.params.repo!,
    pageNumber: readPageParam(page.url),
    viewerId: getUser()?.id,
  });

  let forks = $state<ForkSummary[]>([]);
  let total = $state(0);
  let loading = $state(true);
  let error = $state('');

  $effect(() => {
    if (!isAuthReady()) return;
    void loadForks(request);
    return () => latest.invalidate();
  });

  function pageHref(pageNumber: number) {
    return buildQueryHref(page.url, { page: pageNumber > 1 ? pageNumber : null });
  }

  async function loadForks({ owner, repo, pageNumber }: typeof request) {
    const isCurrent = latest.begin();
    loading = true;
    error = '';
    try {
      const result = await repos.forks(owner, repo, pageNumber, perPage, { signal: isCurrent.signal });
      if (!isCurrent()) return;
      if (pageNumber > result.pagination.total_pages) {
        await goto(pageHref(result.pagination.total_pages), { replaceState: true, keepFocus: true });
        return;
      }
      forks = result.data;
      total = result.pagination.total;
    } catch (e) {
      if (isCurrent()) error = toErrorMessage(e, t('errors.load_failed'));
    } finally {
      if (isCurrent()) loading = false;
    }
  }
</script>

<svelte:head>
  <title>{t('repo.forks')} · {request.owner}/{request.repo} · IronForge</title>
</svelte:head>

<section aria-labelledby="forks-title">
  <h1 id="forks-title">{t('repo.forks')}</h1>

  {#if error}
    <ErrorBanner message={error}>
      <button class="btn-outline btn-sm" type="button" onclick={() => loadForks(request)}>{t('common.retry')}</button>
    </ErrorBanner>
  {:else if loading}
    <LoadingState />
  {:else if !forks.length}
    <EmptyState title={t('repo.forks_empty')} />
  {:else}
    <p class="total">{t('repo.forks_count', { count: total })}</p>
    <ul class="gh-card forks">
      {#each forks as fork (fork.id)}
        <li>
          <div class="fork-info">
            <div class="fork-name">
              {#if fork.owner_name}
                <a href={`/${encodeURIComponent(fork.owner_name)}/${encodeURIComponent(fork.name)}`}>
                  {fork.owner_name}/{fork.name}
                </a>
              {:else}
                <span>{fork.name}</span>
              {/if}
              {#if fork.is_private}<small class="visibility">{t('repo.private')}</small>{/if}
            </div>
            {#if fork.description}<p>{fork.description}</p>{/if}
          </div>
          <time datetime={fork.created_at}>{formatDateTime(fork.created_at)}</time>
        </li>
      {/each}
    </ul>
    <Pagination {total} {perPage} page={request.pageNumber}
      onPageChange={(next) => void goto(pageHref(next), { keepFocus: true })} />
  {/if}
</section>

<style>
  h1 { margin: 0 0 12px; }
  .total, time, .fork-info p { color: var(--text-secondary); }
  .forks { padding: 0; list-style: none; }
  li { display: flex; flex-wrap: wrap; justify-content: space-between; gap: 6px 16px; padding: 12px 16px; }
  li + li { border-top: 1px solid var(--border); }
  .fork-info { min-width: 0; }
  .fork-info p { margin: 4px 0 0; overflow-wrap: anywhere; }
  .fork-name { display: flex; align-items: baseline; flex-wrap: wrap; gap: 6px; overflow-wrap: anywhere; }
  .visibility { color: var(--text-secondary); border: 1px solid var(--border); border-radius: var(--radius); padding: 0 6px; }
</style>
