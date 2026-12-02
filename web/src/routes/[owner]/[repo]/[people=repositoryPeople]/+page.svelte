<script lang="ts">
  import { goto } from '$app/navigation';
  import { page } from '$app/state';
  import { repos } from '$lib/api/client.svelte';
  import type { Stargazer, Watcher } from '$lib/api/repos';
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
  const listingWatchers = $derived(page.params.people === 'watchers');
  const title = $derived(listingWatchers ? t('repo.watchers') : t('repo.stargazers'));
  const request = $derived({
    owner: page.params.owner!,
    repo: page.params.repo!,
    pageNumber: readPageParam(page.url),
    viewerId: getUser()?.id,
    listingWatchers,
    version: listingWatchers ? repoContext?.watchersVersion : repoContext?.stargazersVersion,
  });

  let people = $state<(Stargazer | Watcher)[]>([]);
  let total = $state(0);
  let loading = $state(true);
  let error = $state('');

  $effect(() => {
    if (!isAuthReady()) return;
    void loadPeople(request);
    return () => latest.invalidate();
  });

  function pageHref(pageNumber: number) {
    return buildQueryHref(page.url, { page: pageNumber > 1 ? pageNumber : null });
  }

  async function loadPeople({ owner, repo, pageNumber, listingWatchers }: typeof request) {
    const isCurrent = latest.begin();
    loading = true;
    error = '';
    try {
      const list = listingWatchers ? repos.watchers : repos.stargazers;
      const result = await list(owner, repo, pageNumber, perPage, { signal: isCurrent.signal });
      if (!isCurrent()) return;
      if (pageNumber > result.pagination.total_pages) {
        await goto(pageHref(result.pagination.total_pages), { replaceState: true, keepFocus: true });
        return;
      }
      people = result.data;
      total = result.pagination.total;
    } catch (e) {
      if (isCurrent()) error = toErrorMessage(e, t('errors.load_failed'));
    } finally {
      if (isCurrent()) loading = false;
    }
  }
</script>

<svelte:head>
  <title>{title} · {request.owner}/{request.repo} · IronForge</title>
</svelte:head>

<section aria-labelledby="repository-people-title">
  <h1 id="repository-people-title">{title}</h1>

  {#if error}
    <ErrorBanner message={error}>
      <button class="btn-outline btn-sm" type="button" onclick={() => loadPeople(request)}>{t('common.retry')}</button>
    </ErrorBanner>
  {:else if loading}
    <LoadingState />
  {:else if !people.length}
    <EmptyState title={listingWatchers ? t('repo.watchers_empty') : t('repo.stargazers_empty')} />
  {:else}
    <p class="total">{listingWatchers ? t('repo.watchers_count', { count: total }) : t('repo.stargazers_count', { count: total })}</p>
    <ul class="gh-card people">
      {#each people as person (person.id)}
        {@const time = 'updated_at' in person ? person.updated_at : person.created_at}
        <li>
          {#if person.username}
            <a href={`/${encodeURIComponent(person.username)}`}>@{person.username}</a>
          {:else}
            <span>{t('repo.account_unavailable')}</span>
          {/if}
          <time datetime={time}>{formatDateTime(time)}</time>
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
  .people { padding: 0; list-style: none; }
  li { display: flex; flex-wrap: wrap; justify-content: space-between; gap: 6px 16px; padding: 12px 16px; }
  li + li { border-top: 1px solid var(--border); }
  li a { overflow-wrap: anywhere; }
</style>
