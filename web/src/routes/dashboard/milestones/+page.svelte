<script lang="ts">
  import { goto } from '$app/navigation';
  import { page } from '$app/state';
  import { milestones, type WorkspaceMilestone } from '$lib/api/milestones';
  import EmptyState from '$lib/components/EmptyState.svelte';
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import LoadingState from '$lib/components/LoadingState.svelte';
  import Pagination from '$lib/components/Pagination.svelte';
  import MilestoneGrid from '$lib/components/milestones/MilestoneGrid.svelte';
  import { createT } from '$lib/i18n';
  import { getUser, isAuthReady, isLoggedIn } from '$lib/stores/auth.svelte';
  import { toErrorMessage } from '$lib/utils/error';
  import { createLatest } from '$lib/utils/latest';
  import { buildMilestoneIssuesHref } from '$lib/utils/repoUrls';
  import { buildQueryHref, readEnumParam, readPageParam } from '$lib/utils/urlQuery';

  const t = createT();
  const latest = createLatest();
  const perPage = 20;
  const states = ['open', 'closed', 'all'] as const;
  const milestoneState = $derived(readEnumParam(page.url, 'state', 'open', states));
  const q = $derived(page.url.searchParams.get('q')?.trim() ?? '');
  const pageNumber = $derived(readPageParam(page.url));
  const request = $derived({ state: milestoneState, q, page: pageNumber, per_page: perPage, viewer: getUser()?.id });

  let entries = $state<WorkspaceMilestone[]>([]);
  const byId = $derived(new Map(entries.map((entry) => [entry.id, entry])));
  let total = $state(0);
  let loading = $state(true);
  let error = $state('');

  $effect(() => {
    if (!isAuthReady()) return;
    if (!isLoggedIn()) {
      const redirect = page.url.pathname + page.url.search;
      void goto(`/login?${new URLSearchParams({ redirect })}`);
      return;
    }
    void load(request);
    return latest.invalidate;
  });

  async function load({ state, q, page, per_page }: typeof request) {
    const current = latest.begin();
    loading = true;
    error = '';
    try {
      const result = await milestones.workspace({ state, q, page, per_page }, { signal: current.signal });
      if (!current()) return;
      if (page > result.pagination.total_pages) {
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

  function search(event: SubmitEvent & { currentTarget: HTMLFormElement }) {
    event.preventDefault();
    const q = String(new FormData(event.currentTarget).get('q') ?? '').trim();
    const href = buildQueryHref(page.url, { q, page: null });
    if (href === page.url.pathname + page.url.search) {
      void load(request);
    } else {
      void goto(href, { keepFocus: true });
    }
  }

  function changePage(pageNumber: number, replaceState = false) {
    return goto(buildQueryHref(page.url, { page: pageNumber > 1 ? pageNumber : null }), { keepFocus: true, replaceState });
  }

  function issueHref(id: number, state: typeof states[number]) {
    const entry = byId.get(id);
    if (entry?.namespace) return buildMilestoneIssuesHref(entry.namespace, entry.repository, id, state);
  }

  function repositoryInfo(id: number) {
    const entry = byId.get(id);
    if (!entry) return;
    if (!entry.namespace) return { label: entry.repository };
    return {
      label: `${entry.namespace}/${entry.repository}`,
      href: `/${encodeURIComponent(entry.namespace)}/${encodeURIComponent(entry.repository)}/milestones`,
    };
  }
</script>

<svelte:head>
  <title>{t('dashboard.milestones.title')} · IronForge</title>
</svelte:head>

<div class="page-container workspace">
  <a href="/dashboard">{t('dashboard.title')}</a>
  <h1>{t('dashboard.milestones.title')}</h1>

  {#if isAuthReady() && isLoggedIn()}
    <form class="workspace-search" role="search" onsubmit={search}>
      <div>
        <label for="milestone-search">{t('dashboard.milestones.search')}</label>
        <input id="milestone-search" name="q" type="search" value={q} maxlength="200" />
      </div>
      <button class="btn-primary" type="submit">{t('nav.search')}</button>
      {#if q}
        <a href={buildQueryHref(page.url, { q: null, page: null })} class="btn-outline">{t('dashboard.milestones.clear_search')}</a>
      {/if}
    </form>

    <nav class="filters" aria-label={t('issues.milestones.filters')}>
      <a href={buildQueryHref(page.url, { state: null, page: null })} class="btn-outline btn-sm"
        aria-current={milestoneState === 'open' ? 'page' : undefined}>{t('issues.milestones.open')}</a>
      <a href={buildQueryHref(page.url, { state: 'closed', page: null })} class="btn-outline btn-sm"
        aria-current={milestoneState === 'closed' ? 'page' : undefined}>{t('issues.milestones.closed')}</a>
      <a href={buildQueryHref(page.url, { state: 'all', page: null })} class="btn-outline btn-sm"
        aria-current={milestoneState === 'all' ? 'page' : undefined}>{t('common.all')}</a>
    </nav>

    {#if loading}
      <LoadingState />
    {:else if error}
      <ErrorBanner message={error}>
        <button type="button" class="btn-outline btn-sm" onclick={() => load(request)}>{t('common.retry')}</button>
      </ErrorBanner>
    {:else if entries.length}
      <p class="total" role="status">{t('dashboard.milestones.total', { count: total })}</p>
      <MilestoneGrid items={entries} {issueHref} {repositoryInfo} />
      <Pagination {total} page={pageNumber} {perPage} onPageChange={changePage} />
    {:else}
      <EmptyState title={t('dashboard.milestones.empty')} />
    {/if}
  {/if}
</div>

<style>
  .workspace { max-width: 1040px; }
  h1 { margin: 8px 0 16px; }
  .workspace-search, .filters { display: flex; flex-wrap: wrap; gap: 8px; margin-bottom: 16px; align-items: end; }
  .workspace-search div { display: grid; gap: 6px; flex: 1 1 14rem; max-width: 28rem; min-width: 0; }
  .workspace-search input { width: 100%; min-width: 0; }
  .filters a[aria-current='page'] { color: var(--accent); border-color: var(--accent); }
  .total { color: var(--text-secondary); font-size: 13px; }
</style>
