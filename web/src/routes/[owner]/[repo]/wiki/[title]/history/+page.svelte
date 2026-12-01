<script lang="ts">
  import { goto } from '$app/navigation';
  import { page } from '$app/state';
  import { wiki } from '$lib/api/wiki';
  import EmptyState from '$lib/components/EmptyState.svelte';
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import LoadingState from '$lib/components/LoadingState.svelte';
  import Pagination from '$lib/components/Pagination.svelte';
  import EditorDiffPane from '$lib/components/editor/EditorDiffPane.svelte';
  import { createT, formatDate } from '$lib/i18n';
  import { getUser, isAuthReady } from '$lib/stores/auth.svelte';
  import type { WikiRevision, WikiRevisionSummary } from '$lib/types/entities';
  import { toErrorMessage } from '$lib/utils/error';
  import { createLatest } from '$lib/utils/latest';
  import { buildQueryHref, readPageParam, readPositiveIntParam } from '$lib/utils/urlQuery';

  const t = createT();
  const latest = createLatest();
  const perPage = 20;
  const scope = $derived({
    owner: page.params.owner!,
    repo: page.params.repo!,
    title: page.params.title!,
    viewer: getUser()?.id,
  });
  const scopeKey = $derived(JSON.stringify([scope.owner, scope.repo, scope.title, scope.viewer]));
  const wikiPath = $derived(`/${encodeURIComponent(scope.owner)}/${encodeURIComponent(scope.repo)}/wiki/${encodeURIComponent(scope.title)}`);
  const revisionId = $derived(readPositiveIntParam(page.url, 'revision'));
  const compareId = $derived(readPositiveIntParam(page.url, 'compare'));
  const request = $derived({
    ...scope,
    pageNumber: readPageParam(page.url),
    revisionId,
    compareId,
    invalid: (page.url.searchParams.has('revision') && !revisionId)
      || (page.url.searchParams.has('compare') && (!compareId || !revisionId || compareId === revisionId)),
  });
  const historyHref = $derived(buildQueryHref(page.url, { revision: null, compare: null }));

  let revisions = $state<WikiRevisionSummary[]>([]);
  let total = $state(0);
  let revision = $state<WikiRevision | null>(null);
  let comparison = $state<WikiRevision | null>(null);
  let baseline = $state<WikiRevisionSummary | null>(null);
  let loading = $state(true);
  let error = $state('');

  $effect(() => {
    scopeKey;
    baseline = null;
  });

  $effect(() => {
    if (!isAuthReady()) return;
    void load(request);
    return latest.invalidate;
  });

  function revisionHref(id: number, compare?: number) {
    return buildQueryHref(page.url, { revision: id, compare: compare ?? null });
  }

  function changePage(next: number, replaceState = false) {
    return goto(buildQueryHref(page.url, { page: next <= 1 ? null : next }), { keepFocus: true, replaceState });
  }

  async function load({ owner, repo, title, pageNumber, revisionId, compareId, invalid }: typeof request) {
    const current = latest.begin();
    const options = { signal: current.signal };
    revision = null;
    comparison = null;
    revisions = [];
    error = '';
    loading = true;
    try {
      if (invalid) {
        error = t('wiki.invalid_revision_selection');
        return;
      }
      if (revisionId) {
        const [target, base] = await Promise.all([
          wiki.getRevision(owner, repo, title, revisionId, options),
          compareId ? wiki.getRevision(owner, repo, title, compareId, options) : null,
        ]);
        if (current()) {
          revision = target;
          comparison = base;
        }
        return;
      }
      const result = await wiki.listRevisionSummaries(owner, repo, title, pageNumber, perPage, options);
      if (!current()) return;
      if (pageNumber > result.pagination.total_pages) {
        await changePage(result.pagination.total_pages, true);
        return;
      }
      revisions = result.data;
      total = result.pagination.total;
    } catch (e) {
      if (current()) error = toErrorMessage(e, t('errors.load_failed'));
    } finally {
      if (current()) loading = false;
    }
  }
</script>

<svelte:head>
  <title>{t('wiki.history')} · {scope.title} · {scope.owner}/{scope.repo} · IronForge</title>
</svelte:head>

<nav class="breadcrumb" aria-label={t('wiki.history')}>
  <a href={wikiPath}>{scope.title}</a>
  {#if request.revisionId || request.invalid}
    <a href={historyHref}>{t('wiki.back_to_history')}</a>
  {/if}
</nav>

{#if loading}
  <LoadingState />
{:else if error}
  <h1>{t('wiki.revision_history')}</h1>
  <ErrorBanner message={error}>
    {#if !request.invalid}
      <button class="btn-outline btn-sm" type="button" onclick={() => load(request)}>{t('common.retry')}</button>
    {/if}
  </ErrorBanner>
{:else if revision}
  {#if comparison}
    <h1>{t('wiki.comparison_title', { from: comparison.version, to: revision.version })}</h1>
    <p class="context">
      <a href={revisionHref(comparison.id)}>{t('wiki.view_numbered_revision', { version: comparison.version })}</a>
      <a href={revisionHref(revision.id)}>{t('wiki.view_numbered_revision', { version: revision.version })}</a>
    </p>
    <div class="gh-card diff">
      <EditorDiffPane
        original={comparison.content}
        current={revision.content}
        changed={comparison.content !== revision.content}
      />
    </div>
  {:else}
    <h1>{t('wiki.revision_title', { id: revision.version })}</h1>
    <p class="muted"><time datetime={revision.created_at}>{formatDate(revision.created_at)}</time></p>
    {#if revision.message}<p>{revision.message}</p>{/if}
    <pre class="gh-card snapshot">{revision.content}</pre>
  {/if}
{:else}
  <h1>{t('wiki.revision_history')}</h1>
  {#if baseline}
    <div class="context" role="status">
      <p>{t('wiki.baseline_selected', { version: baseline.version })}</p>
      <button class="btn-outline btn-sm" type="button" onclick={() => (baseline = null)}>{t('common.cancel')}</button>
    </div>
  {/if}
  {#if !revisions.length}
    <EmptyState title={t('wiki.noRevisions')} />
  {:else}
    <ul class="gh-card history-list">
      {#each revisions as entry (entry.id)}
        <li>
          <div class="revision-summary">
            <div class="context">
              <a href={revisionHref(entry.id)}>{t('wiki.revision_title', { id: entry.version })}</a>
              <time class="muted" datetime={entry.created_at}>{formatDate(entry.created_at)}</time>
            </div>
            {#if entry.message}<p>{entry.message}</p>{/if}
          </div>
          <div class="context">
            <button
              class="btn-outline btn-sm"
              type="button"
              aria-label={t('wiki.set_numbered_baseline', { version: entry.version })}
              aria-pressed={baseline?.id === entry.id}
              onclick={() => (baseline = entry)}
            >{t('wiki.set_baseline')}</button>
            {#if baseline && baseline.id !== entry.id}
              <a class="btn-primary btn-sm" href={revisionHref(entry.id, baseline.id)}
                aria-label={t('wiki.compare_numbered_revision', { version: entry.version })}>
                {t('wiki.compare')}
              </a>
            {/if}
          </div>
        </li>
      {/each}
    </ul>
    <Pagination {total} page={request.pageNumber} {perPage} onPageChange={changePage} />
  {/if}
{/if}

<style>
  .breadcrumb, .context { display: flex; align-items: center; gap: 8px 16px; flex-wrap: wrap; }
  .breadcrumb { margin-bottom: 16px; }
  h1 { margin: 0 0 16px; }
  .muted { color: var(--text-secondary); font-size: 13px; }
  .history-list { padding: 0; list-style: none; }
  .history-list li {
    display: flex;
    align-items: center;
    justify-content: space-between;
    flex-wrap: wrap;
    gap: 8px 16px;
    padding: 12px 16px;
  }
  .history-list li + li { border-top: 1px solid var(--border); }
  .revision-summary { min-width: 0; overflow-wrap: anywhere; }
  .revision-summary p { margin: 4px 0 0; }
  button[aria-pressed='true'] { color: var(--accent); border-color: var(--accent); }
  .snapshot { padding: 16px; white-space: pre-wrap; overflow-wrap: anywhere; }
  .diff { overflow: hidden; }
</style>
