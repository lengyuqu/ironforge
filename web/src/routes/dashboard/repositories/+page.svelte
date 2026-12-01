<script lang="ts">
  import { goto } from '$app/navigation';
  import { page } from '$app/state';
  import { repos, type SavedRepository } from '$lib/api/repos';
  import EmptyState from '$lib/components/EmptyState.svelte';
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import LoadingState from '$lib/components/LoadingState.svelte';
  import Pagination from '$lib/components/Pagination.svelte';
  import RepoList from '$lib/components/dashboard/RepoList.svelte';
  import { createT } from '$lib/i18n';
  import { getUser, isAuthReady } from '$lib/stores/auth.svelte';
  import { toErrorMessage } from '$lib/utils/error';
  import { createLatest } from '$lib/utils/latest';
  import { buildQueryHref, readEnumParam, readPageParam } from '$lib/utils/urlQuery';

  const t = createT();
  const latest = createLatest();
  const collections = ['starred', 'watching'] as const;
  const perPage = 20;
  const collection = $derived(readEnumParam(page.url, 'collection', 'starred', collections));
  const query = $derived(page.url.searchParams.get('q')?.trim() ?? '');
  const pageNumber = $derived(readPageParam(page.url));
  const user = $derived(getUser());
  const request = $derived({ collection, q: query, page: pageNumber, per_page: perPage });
  let entries = $state<SavedRepository[]>([]);
  let total = $state(0);
  let loading = $state(true);
  let error = $state('');

  $effect(() => {
    if (!isAuthReady()) return;
    if (!user) {
      const redirect = page.url.pathname + page.url.search;
      void goto(`/login?${new URLSearchParams({ redirect })}`);
      return;
    }
    void load(request);
    return latest.invalidate;
  });

  async function load({ collection, ...filters }: typeof request) {
    const current = latest.begin();
    loading = true;
    error = '';
    try {
      const result = await repos.saved(collection, filters, current.signal);
      if (!current()) return;
      if (filters.page > result.pagination.total_pages) {
        await changePage(result.pagination.total_pages, true);
        return;
      }
      entries = result.data;
      total = result.pagination.total;
    } catch (e) {
      if (current()) error = toErrorMessage(e, t('errors.load_failed'));
    } finally {
      if (current()) loading = false;
    }
  }

  function changePage(next: number, replaceState = false) {
    return goto(buildQueryHref(page.url, { page: next > 1 ? next : null }), { keepFocus: true, replaceState });
  }

  function search(event: SubmitEvent & { currentTarget: HTMLFormElement }) {
    event.preventDefault();
    const q = String(new FormData(event.currentTarget).get('q') ?? '').trim();
    const href = buildQueryHref(page.url, { q, page: null });
    if (href === page.url.pathname + page.url.search) void load(request);
    else void goto(href, { keepFocus: true });
  }
</script>

<svelte:head>
  <title>{t('dashboard.saved.title')} · IronForge</title>
</svelte:head>

<div class="page-container saved-page">
  <a href="/dashboard">{t('dashboard.title')}</a>
  <h1>{t('dashboard.saved.title')}</h1>

  {#if isAuthReady() && user}
    <nav class="collections" aria-label={t('dashboard.saved.title')}>
      {#each collections as name (name)}
        <a class="btn-outline btn-sm" aria-current={collection === name ? 'page' : undefined}
          href={buildQueryHref(page.url, { collection: name === 'starred' ? null : name, page: null })}>
          {t(`dashboard.saved.${name}`)}
        </a>
      {/each}
    </nav>

    <form class="repository-search" role="search" onsubmit={search}>
      <label for="saved-repo-query">
        {t('dashboard.saved.search')}
        <input id="saved-repo-query" name="q" type="search" value={query} maxlength="200" />
      </label>
      <button class="btn-primary" type="submit">{t('nav.search')}</button>
      {#if query}<a class="btn-outline" href={buildQueryHref(page.url, { q: null, page: null })}>{t('dashboard.saved.clear')}</a>{/if}
    </form>

    {#if loading}
      <LoadingState />
    {:else if error}
      <ErrorBanner message={error}>
        <button class="btn-outline btn-sm" type="button" onclick={() => load(request)}>{t('common.retry')}</button>
      </ErrorBanner>
    {:else if entries.length}
      <RepoList repos={entries} />
      <Pagination {total} page={pageNumber} {perPage} onPageChange={changePage} />
    {:else}
      <EmptyState title={query ? t('dashboard.saved.no_results') : t(`dashboard.saved.empty_${collection}`)} />
    {/if}
  {/if}
</div>

<style>
  .saved-page { max-width: 1040px; }
  h1 { margin: 8px 0 16px; }
  .collections, .repository-search { display: flex; flex-wrap: wrap; align-items: end; gap: 8px; margin-bottom: 16px; }
  .collections a[aria-current='page'] { border-color: var(--accent); color: var(--accent); }
  .repository-search label { display: grid; gap: 6px; flex: 1 1 14rem; min-width: 0; max-width: 28rem; }
  .repository-search input { min-width: 0; width: 100%; }
</style>
