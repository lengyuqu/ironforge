<script lang="ts">
  import { toErrorMessage } from '$lib/utils/error';
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import LoadingState from '$lib/components/LoadingState.svelte';
  import EmptyState from '$lib/components/EmptyState.svelte';
  import { isAuthReady, isLoggedIn, isAdmin } from '$lib/stores/auth.svelte';
  import { goto } from '$app/navigation';
  import { page } from '$app/state';
  import { createT } from '$lib/i18n';
  import { createLatest } from '$lib/utils/latest';
  import { buildQueryHref, readPageParam } from '$lib/utils/urlQuery';
  import { admin, type AuditLogEntry } from '$lib/api/client.svelte';
  import AuditFilters from '$lib/components/admin/AuditFilters.svelte';
  import AuditLogTable from '$lib/components/admin/AuditLogTable.svelte';
  import AuditDetailModal from '$lib/components/admin/AuditDetailModal.svelte';

  const t = createT();
  const latest = createLatest();

  let logs = $state<AuditLogEntry[]>([]);
  let currentPage = $derived(readPageParam(page.url));
  let perPage = $state(20);
  let total = $state(0);
  let totalPages = $state(1);
  let loading = $state(true);
  let error = $state('');

  // Filter state synced with URL on navigation/refresh, applied on submit.
  let appliedAction = $derived(page.url.searchParams.get('action') ?? '');
  let appliedResource = $derived(page.url.searchParams.get('resource_type') ?? '');
  let actionFilter = $derived(appliedAction);
  let resourceFilter = $derived(appliedResource);

  // Detail modal
  let selectedLog = $state<AuditLogEntry | null>(null);

  $effect(() => {
    if (!isAuthReady()) return;
    if (!isLoggedIn()) { goto('/login'); return; }
    if (!isAdmin()) { goto('/dashboard'); return; }
    void loadLogs();
  });

  async function loadLogs() {
    const reqPage = currentPage;
    const reqPerPage = perPage;
    const reqAction = appliedAction || undefined;
    const reqResource = appliedResource || undefined;
    const isCurrent = latest.begin();
    loading = true;
    error = '';
    try {
      const result = await admin.listAuditLogs({
        page: reqPage,
        per_page: reqPerPage,
        action: reqAction,
        resource_type: reqResource,
      });
      if (!isCurrent()) return;
      logs = result.logs;
      total = result.total;
      totalPages = Math.max(1, Math.ceil(result.total / result.per_page));
    } catch (e) {
      if (!isCurrent()) return;
      error = toErrorMessage(e, t('errors.load_failed'));
    } finally {
      if (isCurrent()) {
        loading = false;
      }
    }
  }

  function applyFilter() {
    void goto(
      buildQueryHref(page.url, {
        action: actionFilter.trim() || null,
        resource_type: resourceFilter.trim() || null,
        page: null,
      }),
      { keepFocus: true },
    );
  }

  function clearFilters() {
    actionFilter = '';
    resourceFilter = '';
    void goto(buildQueryHref(page.url, { action: null, resource_type: null, page: null }), {
      keepFocus: true,
    });
  }

  function openDetail(log: AuditLogEntry) {
    selectedLog = log;
  }

  function closeDetail() {
    selectedLog = null;
  }

  function prevPage() {
    if (currentPage > 1) {
      const next = currentPage - 1;
      void goto(buildQueryHref(page.url, { page: next <= 1 ? null : next }), { keepFocus: true });
    }
  }

  function nextPage() {
    if (currentPage < totalPages) {
      void goto(buildQueryHref(page.url, { page: currentPage + 1 }), { keepFocus: true });
    }
  }
</script>

<svelte:head>
  <title>{t('admin.audit.title')} · {t('admin.title')} · IronForge</title>
</svelte:head>

<div class="header">
  <h1>{t('admin.audit.title')}</h1>
  <p class="meta">{total} {t('admin.audit.total')}</p>
</div>

<AuditFilters
  bind:actionFilter
  bind:resourceFilter
  onApply={applyFilter}
  onClear={clearFilters}
/>

{#if error}
  <ErrorBanner message={error} />
{/if}

{#if loading}
  <LoadingState />
{:else if logs.length === 0}
  <EmptyState title={t('admin.audit.empty')} />
{:else}
  <AuditLogTable
    {logs}
    page={currentPage - 1}
    {totalPages}
    onOpenDetail={openDetail}
    onPrevPage={prevPage}
    onNextPage={nextPage}
  />
{/if}

{#if selectedLog}
  <AuditDetailModal log={selectedLog} onClose={closeDetail} />
{/if}

<style>
  .header { margin-bottom: 1rem; }
  h1 { margin: 0 0 0.25rem; }
  .meta { color: var(--text-secondary); margin: 0; }

</style>
