<script lang="ts">
  import { page } from '$app/state';
  import { pulls, type PullCommitsPage } from '$lib/api/pulls';
  import { ApiError } from '$lib/api/_base.svelte';
  import EmptyState from '$lib/components/EmptyState.svelte';
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import LoadingState from '$lib/components/LoadingState.svelte';
  import { createT, formatDate } from '$lib/i18n';
  import { toErrorMessage } from '$lib/utils/error';
  import { createLatest } from '$lib/utils/latest';
  import { buildCommitHref } from '$lib/utils/repoUrls';
  import { buildQueryHref, readPageParam } from '$lib/utils/urlQuery';

  let { owner, repo, number }: { owner: string; repo: string; number: number } = $props();
  const t = createT();
  const latest = createLatest();
  const perPage = 20;
  const pageNumber = $derived(readPageParam(page.url, 'commit_page'));
  const snapshot = $derived(page.url.searchParams.get('commit_snapshot') || undefined);
  let result = $state<PullCommitsPage | null>(null);
  let loading = $state(true);
  let stale = $state(false);
  let error = $state('');

  $effect(() => {
    void load(owner, repo, number, pageNumber, snapshot);
    return latest.invalidate;
  });

  async function load(owner: string, repo: string, number: number, pageNumber: number, snapshot?: string) {
    const current = latest.begin();
    result = null;
    loading = true;
    stale = false;
    error = '';
    try {
      const data = await pulls.commits(owner, repo, number, { offset: (pageNumber - 1) * perPage, limit: perPage, snapshot }, current.signal);
      if (current()) result = data;
    } catch (e) {
      if (!current()) return;
      stale = e instanceof ApiError && e.status === 409;
      error = stale ? t('pulls.commit_list.changed') : toErrorMessage(e, t('errors.load_failed'));
    } finally {
      if (current()) loading = false;
    }
  }

  function pageHref(next: number, revisions?: PullCommitsPage) {
    return buildQueryHref(page.url, {
      commit_page: next > 1 ? next : null,
      commit_snapshot: revisions ? `${revisions.base_sha}:${revisions.head_sha}` : null,
    });
  }
</script>

{#if loading}
  <LoadingState />
{:else if error}
  <ErrorBanner message={error}>
    {#if stale}
      <a class="btn-outline btn-sm" href={pageHref(1)}>{t('pulls.commit_list.reload')}</a>
    {:else}
      <button class="btn-outline btn-sm" type="button" onclick={() => load(owner, repo, number, pageNumber, snapshot)}>{t('common.retry')}</button>
    {/if}
  </ErrorBanner>
{:else if result}
  {#if result.commits.length}
    <ul class="commit-list surface">
      {#each result.commits as commit (commit.sha)}
        <li>
          <div class="commit-details">
            <a href={buildCommitHref(owner, repo, '', commit.sha)}>{commit.message || commit.sha.slice(0, 12)}</a>
            <div class="meta text-secondary">{commit.author} · {formatDate(commit.date)}</div>
          </div>
          <code title={commit.sha}>{commit.sha.slice(0, 8)}</code>
        </li>
      {/each}
    </ul>
  {:else}
    <EmptyState title={t('pulls.commit_list.empty')} />
  {/if}
  {#if pageNumber > 1 || result.next_offset !== null}
    <nav aria-label={t('common.pagination')}>
      {#if pageNumber > 1}<a class="btn-outline btn-sm" href={pageHref(pageNumber - 1, result)}>{t('common.previous_page')}</a>{/if}
      {#if result.next_offset !== null}<a class="btn-outline btn-sm" href={pageHref(pageNumber + 1, result)}>{t('common.next_page')}</a>{/if}
    </nav>
  {/if}
{/if}

<style>
  .commit-list { list-style: none; margin: 0; padding: 0; }
  .commit-list li { display: flex; justify-content: space-between; align-items: flex-start; gap: 12px; padding: 12px 16px; }
  .commit-list li + li { border-top: 1px solid var(--border); }
  .commit-details { min-width: 0; overflow-wrap: anywhere; }
  .commit-details a { font-weight: 600; }
  .meta, code { font-size: 0.8rem; }
  nav { display: flex; flex-wrap: wrap; gap: 8px; margin-top: 16px; }
</style>
