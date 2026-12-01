<script lang="ts">
  import { goto } from '$app/navigation';
  import { page } from '$app/state';
  import { repos } from '$lib/api/client.svelte';
  import type { Stargazer } from '$lib/api/repos';
  import EmptyState from '$lib/components/EmptyState.svelte';
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import LoadingState from '$lib/components/LoadingState.svelte';
  import Pagination from '$lib/components/Pagination.svelte';
  import { createT, formatDateTime } from '$lib/i18n';
  import { getUser, isAuthReady } from '$lib/stores/auth.svelte';
  import { getRepoContext } from '$lib/stores/repoContext.svelte';
  import { toErrorMessage } from '$lib/utils/error';
  import { createLatest } from '$lib/utils/latest';
  import { buildQueryHref, readPageParam } from '$lib/utils/urlQuery';

  const t = createT();
  const latest = createLatest();
  const repoContext = getRepoContext();
  const perPage = 20;
  const request = $derived({
    owner: page.params.owner!,
    repo: page.params.repo!,
    pageNumber: readPageParam(page.url),
    viewerId: getUser()?.id,
    version: repoContext?.stargazersVersion,
  });

  let stargazers = $state<Stargazer[]>([]);
  let total = $state(0);
  let loading = $state(true);
  let error = $state('');

  $effect(() => {
    if (!isAuthReady()) return;
    void loadStargazers(request);
    return () => latest.invalidate();
  });

  function pageHref(pageNumber: number) {
    return buildQueryHref(page.url, { page: pageNumber > 1 ? pageNumber : null });
  }

  async function loadStargazers({ owner, repo, pageNumber }: typeof request) {
    const isCurrent = latest.begin();
    loading = true;
    error = '';
    try {
      const result = await repos.stargazers(owner, repo, pageNumber, perPage, { signal: isCurrent.signal });
      if (!isCurrent()) return;
      if (pageNumber > result.pagination.total_pages) {
        await goto(pageHref(result.pagination.total_pages), { replaceState: true, keepFocus: true });
        return;
      }
      stargazers = result.data;
      total = result.pagination.total;
    } catch (e) {
      if (isCurrent()) error = toErrorMessage(e, t('errors.load_failed'));
    } finally {
      if (isCurrent()) loading = false;
    }
  }
</script>

<svelte:head>
  <title>{t('repo.stargazers')} · {request.owner}/{request.repo} · IronForge</title>
</svelte:head>

<section aria-labelledby="stargazers-title">
  <h1 id="stargazers-title">{t('repo.stargazers')}</h1>

  {#if error}
    <ErrorBanner message={error}>
      <button class="btn-outline btn-sm" type="button" onclick={() => loadStargazers(request)}>{t('common.retry')}</button>
    </ErrorBanner>
  {:else if loading}
    <LoadingState />
  {:else if !stargazers.length}
    <EmptyState title={t('repo.stargazers_empty')} />
  {:else}
    <p class="total">{t('repo.stargazers_count', { count: total })}</p>
    <ul class="gh-card stargazers">
      {#each stargazers as star (star.id)}
        <li>
          {#if star.username}
            <a href={`/${encodeURIComponent(star.username)}`}>@{star.username}</a>
          {:else}
            <span>{t('repo.stargazer_unavailable')}</span>
          {/if}
          <time datetime={star.created_at}>{formatDateTime(star.created_at)}</time>
        </li>
      {/each}
    </ul>
    <Pagination {total} {perPage} page={request.pageNumber}
      onPageChange={(next) => void goto(pageHref(next), { keepFocus: true })} />
  {/if}
</section>

<style>
  h1 { margin: 0 0 12px; }
  .total, time { color: var(--text-secondary); }
  .stargazers { padding: 0; list-style: none; }
  li { display: flex; flex-wrap: wrap; justify-content: space-between; gap: 6px 16px; padding: 12px 16px; }
  li + li { border-top: 1px solid var(--border); }
  li a { overflow-wrap: anywhere; }
</style>
