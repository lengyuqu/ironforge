<script lang="ts">
  import { goto } from '$app/navigation';
  import { page } from '$app/state';
  import { onDestroy } from 'svelte';
  import { timeTracking } from '$lib/api/timeTracking';
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import TimeEntryForm from '$lib/components/issues/TimeEntryForm.svelte';
  import TimeEntryList from '$lib/components/issues/TimeEntryList.svelte';
  import { createT } from '$lib/i18n';
  import { isLoggedIn } from '$lib/stores/auth.svelte';
  import { getRepoContext } from '$lib/stores/repoContext.svelte';
  import type { TimeEntry } from '$lib/types/entities';
  import { toErrorMessage } from '$lib/utils/error';
  import { createLatest } from '$lib/utils/latest';
  import { buildQueryHref, readPageParam } from '$lib/utils/urlQuery';

  let { owner, repo, issueNumber, pageParam = 'time_page' }: {
    owner: string; repo: string; issueNumber: number; pageParam?: string;
  } = $props();
  const t = createT();
  const latest = createLatest();
  const repoContext = getRepoContext();
  const canWrite = $derived(isLoggedIn() && repoContext?.repoInfo?.viewer_can_write === true);
  const currentPage = $derived(readPageParam(page.url, pageParam));
  let entries = $state<TimeEntry[]>([]);
  let total = $state('');
  let totalPages = $state(1);
  let loading = $state(true);
  let error = $state('');
  let active = true;
  onDestroy(() => { active = false; });

  $effect(() => {
    void load();
    return latest.invalidate;
  });

  function changePage(next: number, replaceState = false) {
    return goto(buildQueryHref(page.url, { [pageParam]: next > 1 ? next : null }), { keepFocus: true, noScroll: true, replaceState });
  }

  async function load() {
    if (!active) return;
    const current = latest.begin();
    const requestedPage = currentPage;
    loading = true;
    error = '';
    try {
      const [list, summary] = await Promise.all([
        timeTracking.list(owner, repo, issueNumber, requestedPage, 20, current.signal),
        timeTracking.total(owner, repo, issueNumber, current.signal),
      ]);
      if (!current()) return;
      if (requestedPage > list.pagination.total_pages) {
        await changePage(list.pagination.total_pages, true);
        return;
      }
      entries = list.data;
      totalPages = list.pagination.total_pages;
      total = summary.total_formatted;
    } catch (e) {
      if (current()) error = toErrorMessage(e, t('errors.load_failed'));
    } finally {
      if (current()) loading = false;
    }
  }
</script>

<section aria-labelledby="issue-time-heading" class="issue-time">
  <div class="time-heading">
    <h2 id="issue-time-heading">{t('time_tracking.tracked_time')}</h2>
    {#if total && !error}<p role="status">{t('time_tracking.total', { time: total })}</p>{/if}
  </div>
  {#if canWrite}<TimeEntryForm {owner} {repo} {issueNumber} onAdded={load} />{/if}
  {#if error}
    <ErrorBanner message={error}>
      <button type="button" class="btn-outline btn-sm" onclick={load}>{t('common.retry')}</button>
    </ErrorBanner>
  {:else}
    <TimeEntryList {owner} {repo} {issueNumber} {entries} {loading} {currentPage} {totalPages}
      canDelete={canWrite} onPageChange={changePage} onRefresh={load} />
  {/if}
</section>

<style>
  .issue-time { min-width: 0; margin-block: 16px; }
  .time-heading { display: flex; align-items: center; justify-content: space-between; flex-wrap: wrap; gap: 8px; margin-bottom: 10px; }
  h2, p { margin: 0; }
  p { color: var(--text-secondary); }
</style>
