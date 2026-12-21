<script lang="ts">
  import { loginLink } from '$lib/utils/authReturn';
  // Admin runners page — orchestration layer: auth guard, list loading
  // and pagination. Registration (with token banner) and delete
  // confirmation are handled by the self-contained components.
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import LoadingState from '$lib/components/LoadingState.svelte';
  import EmptyState from '$lib/components/EmptyState.svelte';
  import { goto } from '$app/navigation';
  import { page } from '$app/state';
  import { createT } from '$lib/i18n';
  import { runners, type RunnerListItem } from '$lib/api/client.svelte';
  import { isAdmin, isAuthReady, isLoggedIn } from '$lib/stores/auth.svelte';
  import { toErrorMessage } from '$lib/utils/error';
  import { createLatest } from '$lib/utils/latest';
  import { buildQueryHref, readPageParam } from '$lib/utils/urlQuery';
  import RunnerRegisterForm from '$lib/components/admin/RunnerRegisterForm.svelte';
  import RunnerTable from '$lib/components/admin/RunnerTable.svelte';
  import RunnerDeleteModal from '$lib/components/admin/RunnerDeleteModal.svelte';

  const t = createT();
  const latest = createLatest();

  let runnerList = $state<RunnerListItem[]>([]);
  let currentPage = $derived(readPageParam(page.url));
  let perPage = $state(20);
  let total = $state(0);
  let totalPages = $state(1);
  let loading = $state(true);
  let error = $state('');
  let deleteTarget = $state<RunnerListItem | null>(null);

  $effect(() => {
    if (!isAuthReady()) return;
    if (!isLoggedIn()) {
      goto(loginLink(page.url));
      return;
    }
    if (!isAdmin()) {
      goto('/dashboard');
      return;
    }
    void loadRunners();
  });

  async function loadRunners() {
    const reqPage = currentPage;
    const reqPerPage = perPage;
    const isCurrent = latest.begin();
    loading = true;
    error = '';
    try {
      const result = await runners.list(reqPage, reqPerPage);
      if (!isCurrent()) return;
      runnerList = result.data;
      total = result.pagination?.total ?? runnerList.length;
      totalPages = result.pagination?.total_pages ?? 1;
    } catch (e: unknown) {
      if (!isCurrent()) return;
      error = toErrorMessage(e, t('errors.load_failed', 'Load failed'));
    } finally {
      if (isCurrent()) {
        loading = false;
      }
    }
  }

  function prevPage() {
    if (currentPage > 1) {
      const next = currentPage - 1;
      void goto(buildQueryHref(page.url, { page: next <= 1 ? null : next }), { reset: false });
    }
  }

  function nextPage() {
    if (currentPage < totalPages) {
      void goto(buildQueryHref(page.url, { page: currentPage + 1 }), { reset: false });
    }
  }
</script>

<svelte:head>
  <title>{t('admin.runners.title')} · IronForge</title>
</svelte:head>

<div class="header">
  <h1>{t('admin.runners.title')}</h1>
  <p class="meta">{total} {t('admin.runners.total')}</p>
</div>

{#if error}
  <ErrorBanner message={error} />
{/if}

<RunnerRegisterForm onRegistered={loadRunners} />

{#if loading}
  <LoadingState />
{:else if runnerList.length === 0}
  <EmptyState title={t('admin.runners.empty')} />
{:else}
  <RunnerTable items={runnerList} onDelete={(runner) => (deleteTarget = runner)} />

  {#if totalPages > 1}
    <div class="pagination">
      <button onclick={prevPage} disabled={currentPage <= 1}>{t('common.previous')}</button>
      <span>{t('common.page_of', { page: currentPage, total: totalPages })}</span>
      <button onclick={nextPage} disabled={currentPage >= totalPages}>{t('common.next')}</button>
    </div>
  {/if}
{/if}

{#if deleteTarget}
  <RunnerDeleteModal
    runner={deleteTarget}
    onClose={() => (deleteTarget = null)}
    onDeleted={loadRunners}
  />
{/if}

<style>
  .header {
    margin-bottom: 1.5rem;
  }

  h1 {
    margin: 0 0 0.25rem;
  }

  .meta{
    color: var(--text-secondary);
  }

  .pagination {
    display: flex;
    align-items: center;
    gap: 1rem;
    margin-top: 1rem;
  }

  .pagination button {
    background: var(--bg-primary);
    border: 1px solid var(--border);
    color: var(--text-primary);
    border-radius: 6px;
    padding: 0.45rem 0.8rem;
    cursor: pointer;
  }

  .pagination button:disabled {
    opacity: 0.6;
    cursor: not-allowed;
  }
</style>
