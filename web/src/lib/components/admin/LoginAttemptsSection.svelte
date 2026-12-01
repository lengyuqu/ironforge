<script lang="ts">
  import { goto } from '$app/navigation';
  import { page } from '$app/state';
  import { admin, type LoginAttemptEntry } from '$lib/api/client.svelte';
  import EmptyState from '$lib/components/EmptyState.svelte';
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import FormField from '$lib/components/FormField.svelte';
  import LoadingState from '$lib/components/LoadingState.svelte';
  import Pagination from '$lib/components/Pagination.svelte';
  import { createT, formatDateTime } from '$lib/i18n';
  import { toErrorMessage } from '$lib/utils/error';
  import { createLatest } from '$lib/utils/latest';
  import { buildQueryHref, readEnumParam, readPageParam } from '$lib/utils/urlQuery';

  const t = createT();
  const latest = createLatest();
  const perPage = 20;
  const statuses = ['all', 'failure', 'success'] as const;

  const applied = $derived({
    pageNumber: readPageParam(page.url),
    username: page.url.searchParams.get('username') ?? '',
    provider: page.url.searchParams.get('auth_provider') ?? '',
    status: readEnumParam(page.url, 'status', 'all', statuses),
    start: page.url.searchParams.get('start_time') ?? '',
    end: page.url.searchParams.get('end_time') ?? '',
  });

  let attempts = $state<LoginAttemptEntry[]>([]);
  let total = $state(0);
  let loading = $state(true);
  let error = $state('');
  let filterError = $state('');
  let username = $derived(applied.username);
  let provider = $derived(applied.provider);
  let status = $derived(applied.status);
  let startTime = $derived(toLocalInput(applied.start));
  let endTime = $derived(toLocalInput(applied.end));

  $effect(() => {
    filterError = '';
    void loadAttempts(applied);
    return () => latest.invalidate();
  });

  function toLocalInput(value: string) {
    const date = new Date(value);
    if (!Number.isFinite(date.getTime())) return '';
    return new Date(date.getTime() - date.getTimezoneOffset() * 60_000).toISOString().slice(0, 16);
  }

  function pageHref(pageNumber: number) {
    return buildQueryHref(page.url, { page: pageNumber > 1 ? pageNumber : null });
  }

  async function loadAttempts(filters: typeof applied) {
    const isCurrent = latest.begin();
    loading = true;
    error = '';
    try {
      const result = await admin.listLoginAttempts({
        page: filters.pageNumber,
        per_page: perPage,
        username: filters.username.trim() || undefined,
        auth_provider: filters.provider.trim() || undefined,
        success: filters.status === 'all' ? undefined : filters.status === 'success',
        start_time: filters.start || undefined,
        end_time: filters.end || undefined,
      }, { signal: isCurrent.signal });
      if (!isCurrent()) return;
      const lastPage = Math.max(1, Math.ceil(result.total / result.per_page));
      if (filters.pageNumber > lastPage) {
        await goto(pageHref(lastPage), { replaceState: true, keepFocus: true });
        return;
      }
      attempts = result.attempts;
      total = result.total;
    } catch (e) {
      if (isCurrent()) error = toErrorMessage(e, t('errors.load_failed'));
    } finally {
      if (isCurrent()) loading = false;
    }
  }

  function applyFilters(event: SubmitEvent) {
    event.preventDefault();
    filterError = '';
    const start = startTime ? new Date(startTime) : null;
    const end = endTime ? new Date(endTime) : null;
    if ((start && !Number.isFinite(start.getTime())) || (end && !Number.isFinite(end.getTime()))) {
      filterError = t('admin.login_attempts.invalid_time');
      return;
    }
    if (start && end && start > end) {
      filterError = t('admin.login_attempts.invalid_range');
      return;
    }
    navigateToFilters(buildQueryHref(page.url, {
      username: username.trim(),
      auth_provider: provider.trim(),
      status: status === 'all' ? null : status,
      start_time: start?.toISOString(),
      end_time: end?.toISOString(),
      page: null,
    }));
  }

  function clearFilters() {
    username = '';
    provider = '';
    status = 'all';
    startTime = '';
    endTime = '';
    filterError = '';
    navigateToFilters(buildQueryHref(page.url, {
      username: null, auth_provider: null, status: null, start_time: null, end_time: null, page: null,
    }));
  }

  function navigateToFilters(href: string) {
    if (href === page.url.pathname + page.url.search) {
      void loadAttempts(applied);
    } else {
      void goto(href, { keepFocus: true });
    }
  }
</script>

<div class="section surface">
  <form class="login-filters" onsubmit={applyFilters}>
    <FormField label={t('admin.login_attempts.username')}>
      {#snippet children({ id })}
        <input {id} bind:value={username} maxlength="255" />
      {/snippet}
    </FormField>
    <FormField label={t('admin.login_attempts.provider')}>
      {#snippet children({ id })}
        <input {id} bind:value={provider} maxlength="20" placeholder={t('admin.login_attempts.provider_placeholder')} />
      {/snippet}
    </FormField>
    <FormField label={t('admin.login_attempts.result')}>
      {#snippet children({ id })}
        <select
          {id}
          value={status}
          onchange={(event) => {
            status = statuses.find((option) => option === event.currentTarget.value) ?? 'all';
          }}
        >
          <option value="all">{t('admin.login_attempts.status_all')}</option>
          <option value="failure">{t('admin.login_attempts.status_failure')}</option>
          <option value="success">{t('admin.login_attempts.status_success')}</option>
        </select>
      {/snippet}
    </FormField>
    <FormField label={t('admin.login_attempts.start_time')}>
      {#snippet children({ id })}
        <input {id} type="datetime-local" bind:value={startTime} />
      {/snippet}
    </FormField>
    <FormField label={t('admin.login_attempts.end_time')}>
      {#snippet children({ id })}
        <input {id} type="datetime-local" bind:value={endTime} />
      {/snippet}
    </FormField>
    <div class="filter-actions">
      <button class="btn-primary" type="submit">{t('admin.login_attempts.apply')}</button>
      <button class="btn-secondary" type="button" onclick={clearFilters}>{t('admin.login_attempts.clear')}</button>
    </div>
  </form>
  {#if filterError}<ErrorBanner message={filterError} />{/if}

  <div class="section-heading">
    <span class="text-secondary">{#if !loading && !error}{t('admin.login_attempts.matching', { total })}{/if}</span>
    <button class="btn-secondary" type="button" disabled={loading} onclick={() => loadAttempts(applied)}>
      {t('admin.login_attempts.refresh')}
    </button>
  </div>
  {#if error}
    <ErrorBanner message={error} />
  {:else if loading}
    <LoadingState />
  {:else if attempts.length === 0}
    <EmptyState title={t('admin.login_attempts.empty')} />
  {:else}
    <div class="login-attempt-list">
      {#each attempts as attempt (attempt.id)}
        <div class="login-attempt-row">
          <span class="attempt-status" class:success={attempt.success}>{attempt.success ? t('admin.login_attempts.success') : t('admin.login_attempts.failed')}</span>
          <div class="attempt-identity">
            <strong>{attempt.username}</strong>
            <span>{attempt.auth_provider}{attempt.failure_reason ? ` · ${attempt.failure_reason}` : ''}</span>
          </div>
          <span title={attempt.user_agent || ''}>{attempt.ip_address || t('admin.login_attempts.unknown_ip')}</span>
          <time datetime={attempt.created_at}>{formatDateTime(attempt.created_at)}</time>
        </div>
      {/each}
    </div>
    <Pagination {total} {perPage} page={applied.pageNumber}
      onPageChange={(next) => void goto(pageHref(next), { keepFocus: true })} />
  {/if}
</div>

<style>
  .section {
    padding: 16px;
    margin-bottom: 16px;
  }

  .section-heading, .filter-actions { display: flex; flex-wrap: wrap; align-items: center; gap: 8px; }
  .section-heading { justify-content: space-between; margin: 0 0 12px; }

  .login-filters { display: grid; grid-template-columns: repeat(3, minmax(0, 1fr)); gap: 0 12px; align-items: end; }
  .filter-actions { align-self: center; margin-bottom: 12px; }
  .login-filters input, .login-filters select { width: 100%; min-width: 0; }

  .login-attempt-list { border: 1px solid var(--border); border-radius: var(--radius); overflow: hidden; }

  .login-attempt-row {
    display: grid;
    grid-template-columns: minmax(60px, auto) minmax(0, 1fr) minmax(0, 0.7fr) minmax(0, auto);
    align-items: center;
    gap: 12px;
    padding: 9px 10px;
    border-bottom: 1px solid var(--border);
    font-size: 12px;
    overflow-wrap: anywhere;
  }
  .login-attempt-row:last-child { border-bottom: 0; }

  .attempt-status { color: var(--red); font-weight: 600; }
  .attempt-status.success { color: var(--green); }

  .attempt-identity { display: flex; flex-direction: column; min-width: 0; }
  .attempt-identity span,
  .login-attempt-row time { color: var(--text-secondary); }

  @media (max-width: 720px) {
    .login-filters { grid-template-columns: 1fr; }
    .login-attempt-row { grid-template-columns: minmax(60px, 0.4fr) minmax(0, 1fr); }
  }
</style>
