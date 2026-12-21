<script lang="ts">
  import { loginLink } from '$lib/utils/authReturn';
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
  import AuditFilters, { type AuditFilterValues } from '$lib/components/admin/AuditFilters.svelte';
  import AuditLogTable from '$lib/components/admin/AuditLogTable.svelte';
  import AuditDetailModal from '$lib/components/admin/AuditDetailModal.svelte';

  const t = createT();
  const latest = createLatest();

  let logs = $state<AuditLogEntry[]>([]);
  let currentPage = $derived(readPageParam(page.url));
  const perPage = 20;
  let total = $state(0);
  let totalPages = $state(1);
  let loading = $state(true);
  let error = $state('');

  const filters = $derived({
    action: page.url.searchParams.get('action') ?? '',
    resource_type: page.url.searchParams.get('resource_type') ?? '',
    user_id: page.url.searchParams.get('user_id') ?? '',
    on_behalf_of_user_id: page.url.searchParams.get('on_behalf_of_user_id') ?? '',
    start_time: page.url.searchParams.get('start_time') ?? '',
    end_time: page.url.searchParams.get('end_time') ?? '',
  } satisfies AuditFilterValues);

  // Detail modal
  let selectedLog = $state<AuditLogEntry | null>(null);

  $effect(() => {
    if (!isAuthReady()) return;
    if (!isLoggedIn()) { goto(loginLink(page.url)); return; }
    if (!isAdmin()) { goto('/dashboard'); return; }
    selectedLog = null;
    void loadLogs(currentPage, filters);
    return latest.invalidate;
  });

  async function loadLogs(reqPage: number, filter: AuditFilterValues) {
    const isCurrent = latest.begin();
    loading = true;
    error = '';
    try {
      const result = await admin.listAuditLogs({
        page: reqPage,
        per_page: perPage,
        action: filter.action || undefined,
        resource_type: filter.resource_type || undefined,
        user_id: filter.user_id || undefined,
        on_behalf_of_user_id: filter.on_behalf_of_user_id || undefined,
        start_time: filter.start_time || undefined,
        end_time: filter.end_time || undefined,
      }, { signal: isCurrent.signal });
      if (!isCurrent()) return;
      const last = Math.max(1, Math.ceil(result.total / result.per_page));
      if (reqPage > last) {
        await goto(buildQueryHref(page.url, { page: last <= 1 ? null : last }), { replaceState: true, reset: false });
        return;
      }
      logs = result.logs;
      total = result.total;
      totalPages = last;
    } catch (e) {
      if (!isCurrent()) return;
      error = toErrorMessage(e, t('errors.load_failed'));
    } finally {
      if (isCurrent()) {
        loading = false;
      }
    }
  }

  function applyFilter(next: AuditFilterValues) {
    const href = buildQueryHref(page.url, { ...next, page: null });
    if (href === page.url.pathname + page.url.search) {
      void loadLogs(1, next);
    } else {
      void goto(href, { reset: false });
    }
  }

  function clearFilters() {
    applyFilter({
      action: '', resource_type: '', user_id: '', on_behalf_of_user_id: '', start_time: '', end_time: '',
    });
  }

  function openDetail(log: AuditLogEntry) {
    selectedLog = log;
  }

  function closeDetail() {
    selectedLog = null;
  }

  function filterAccount(field: 'user_id' | 'on_behalf_of_user_id', id: number) {
    closeDetail();
    applyFilter({ ...filters, [field]: String(id) });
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
  <title>{t('admin.audit.title')} · {t('admin.title')} · IronForge</title>
</svelte:head>

<div class="header">
  <h1>{t('admin.audit.title')}</h1>
  <p class="meta" role="status">{#if !loading && !error}{total} {t('admin.audit.total')}{/if}</p>
</div>

<AuditFilters
  {filters}
  onApply={applyFilter}
  onClear={clearFilters}
/>

{#if error}
  <ErrorBanner message={error}>
    <button type="button" class="btn-outline btn-sm" onclick={() => loadLogs(currentPage, filters)}>{t('common.retry')}</button>
  </ErrorBanner>
{:else if loading}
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
  <AuditDetailModal log={selectedLog} onClose={closeDetail} onFilterAccount={filterAccount} />
{/if}

<style>
  .header { margin-bottom: 1rem; }
  h1 { margin: 0 0 0.25rem; }
  .meta { color: var(--text-secondary); margin: 0; }

</style>
