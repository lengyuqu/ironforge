<script lang="ts">
  import { toErrorMessage } from '$lib/utils/error';
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import Pagination from '$lib/components/Pagination.svelte';
  import { goto } from '$app/navigation';
  import { page } from '$app/state';
  import { getRepoContext } from '$lib/stores/repoContext.svelte';
  import { pulls } from '$lib/api/client.svelte';
  import type { PullRequest } from '$lib/types/entities';
  import PullFilterTabs from '$lib/components/pulls/PullFilterTabs.svelte';
  import PullList from '$lib/components/pulls/PullList.svelte';
  import PullCreateForm from '$lib/components/pulls/PullCreateForm.svelte';
  import { createT } from '$lib/i18n';
  import { createLatest } from '$lib/utils/latest';
  import { buildBranchComparisonHref } from '$lib/utils/repoUrls';
  import { buildQueryHref, readEnumParam, readPageParam } from '$lib/utils/urlQuery';

  const t = createT();
  const repoContext = getRepoContext();
  const PER_PAGE = 20;
  const PULL_STATES = ['open', 'closed', 'merged'] as const;

  let owner = $derived(page.params.owner!);
  let repo = $derived(page.params.repo!);

  let prList = $state<PullRequest[]>([]);
  let loading = $state(true);
  let error = $state('');
  let filterState = $derived(readEnumParam(page.url, 'state', 'open', PULL_STATES));
  let currentPage = $derived(readPageParam(page.url));
  let total = $state(0);
  const fromComparison = $derived(page.url.searchParams.get('new') === '1');
  let showCreate = $derived(fromComparison);
  const initialBase = $derived(fromComparison ? page.url.searchParams.get('base') ?? undefined : undefined);
  const initialHead = $derived(fromComparison ? page.url.searchParams.get('head') ?? undefined : undefined);

  const latest = createLatest();

  $effect(() => {
    void loadPRs();
  });

  async function loadPRs() {
    const reqOwner = owner;
    const reqRepo = repo;
    const reqState = filterState;
    const reqPage = currentPage;
    const isCurrent = latest.begin();
    try {
      loading = true;
      error = '';
      const res = await pulls.list(reqOwner, reqRepo, reqState, reqPage, PER_PAGE);
      if (!isCurrent()) return;
      prList = res.data;
      total = res.pagination?.total ?? res.data.length;
      if (reqPage > 1 && res.data.length === 0 && total > 0) {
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

  function changeFilter(next: string) {
    void goto(buildQueryHref(page.url, { state: next === 'open' ? null : next, page: null }), {
      keepFocus: true,
      noScroll: true,
    });
  }

  function changePage(nextPage: number) {
    void goto(buildQueryHref(page.url, { page: nextPage === 1 ? null : nextPage }), {
      keepFocus: true,
    });
  }

  async function handleCreated(number: number) {
    showCreate = false;
    await goto(`/${owner}/${repo}/pulls/${number}`);
  }

  function closeCreate() {
    showCreate = false;
    if (fromComparison) {
      void goto(buildQueryHref(page.url, { new: null, base: null, head: null }), { keepFocus: true });
    }
  }
</script>

<svelte:head>
  <title>{t('repo.tabs.pulls')} · {owner}/{repo} · IronForge</title>
</svelte:head>

<div class="gh-toolbar pulls-toolbar">
  <PullFilterTabs
    filter={filterState}
    onFilterChange={changeFilter}
  />
  <div class="toolbar-actions">
    <a href={buildBranchComparisonHref(owner, repo)} class="btn-secondary">{t('pulls.compare.action')}</a>
    <button class="btn-primary" onclick={() => showCreate ? closeCreate() : (showCreate = true)}>
      {t('pulls.new')}
    </button>
  </div>
</div>

{#if showCreate}
  <PullCreateForm {owner} {repo} defaultBranch={repoContext?.repoInfo?.default_branch}
    {initialBase} {initialHead} onCreated={handleCreated} onCancel={closeCreate} />
{/if}

{#if error}
  <ErrorBanner message={error} />
{/if}

<PullList {owner} {repo} pullRequests={prList} {loading} filter={filterState} />

<Pagination {total} page={currentPage} perPage={PER_PAGE} onPageChange={changePage} />

<style>
  .pulls-toolbar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    flex-wrap: wrap;
    gap: 8px;
    margin-bottom: 16px;
  }
  .toolbar-actions { display: flex; flex-wrap: wrap; gap: 8px; }

</style>
