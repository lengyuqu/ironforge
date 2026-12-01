<script lang="ts">
  import { confirmDialog } from '$lib/components/confirm.svelte';
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import LoadingState from '$lib/components/LoadingState.svelte';
  import Pagination from '$lib/components/Pagination.svelte';
  import { wiki } from '$lib/api/client.svelte';
  import { toast } from '$lib/components/toast.svelte';
  import { toErrorMessage } from '$lib/utils/error';
  import { createLatest } from '$lib/utils/latest';
  import { buildWikiHistoryHref } from '$lib/utils/repoUrls';
  import { createT, formatDate } from '$lib/i18n';
  import type { WikiRevision, WikiRevisionSummary } from '$lib/types/entities';

  const t = createT();
  const perPage = 10;
  const historyLatest = createLatest();
  const previewLatest = createLatest();
  const restoreLatest = createLatest();

  let {
    owner,
    repo,
    title,
    currentVersion,
    onRestored,
  }: {
    owner: string;
    repo: string;
    title: string;
    currentVersion: string;
    onRestored: () => void | Promise<void>;
  } = $props();

  const scope = $derived({ owner, repo, title });
  let pageNumber = $state(1);
  const query = $derived({ ...scope, pageNumber, currentVersion });
  let revisions = $state<WikiRevisionSummary[]>([]);
  let total = $state(0);
  let historyLoading = $state(true);
  let historyError = $state('');
  let openId = $state<number | null>(null);
  let viewingRevision = $state<WikiRevision | null>(null);
  let previewError = $state('');
  let restoring = $state(false);

  $effect(() => {
    scope;
    pageNumber = 1;
    restoring = false;
    return restoreLatest.invalidate;
  });

  $effect(() => {
    void loadHistory(query);
    return () => {
      historyLatest.invalidate();
      previewLatest.invalidate();
    };
  });

  async function loadHistory({ owner, repo, title, pageNumber: page }: typeof query) {
    const current = historyLatest.begin();
    previewLatest.invalidate();
    openId = null;
    viewingRevision = null;
    previewError = '';
    historyLoading = true;
    historyError = '';
    try {
      const result = await wiki.listRevisionSummaries(owner, repo, title, page, perPage, { signal: current.signal });
      if (!current()) return;
      if (page > result.pagination.total_pages) {
        pageNumber = result.pagination.total_pages;
        return;
      }
      revisions = result.data;
      total = result.pagination.total;
    } catch (e) {
      if (current()) historyError = toErrorMessage(e, t('errors.load_failed'));
    } finally {
      if (current()) historyLoading = false;
    }
  }

  async function viewRevision(id: number) {
    if (restoring) return;
    const current = previewLatest.begin();
    openId = openId === id ? null : id;
    viewingRevision = null;
    previewError = '';
    if (openId === null) return;
    try {
      const full = await wiki.getRevision(owner, repo, title, id, { signal: current.signal });
      if (current()) viewingRevision = full;
    } catch (e) {
      if (current()) previewError = toErrorMessage(e, t('errors.load_failed'));
    }
  }

  async function restoreRevision(revision: WikiRevision) {
    if (restoring) return;
    const current = restoreLatest.begin();
    const { owner, repo, title, currentVersion } = query;
    restoring = true;
    try {
      const confirmed = await confirmDialog({
        variant: 'danger',
        title: t('wiki.restore_version'),
        message: t('confirm.wiki_restore', { version: revision.version }),
        confirmLabel: t('wiki.restore_version'),
      });
      if (!confirmed || !current()) return;
      await wiki.update(owner, repo, title, revision.content, currentVersion);
      if (!current()) return;
      toast.success(t('wiki.restored', { version: revision.version }));
      openId = null;
      viewingRevision = null;
      await onRestored();
    } catch (e) {
      if (current()) toast.error(toErrorMessage(e, t('errors.update_failed')));
    } finally {
      if (current()) restoring = false;
    }
  }
</script>

<div class="history-panel">
  <h3>{t('wiki.revision_history')}</h3>
  {#if historyLoading}
    <LoadingState compact />
  {:else if historyError}
    <ErrorBanner message={historyError}>
      <button class="btn-outline btn-sm" type="button" onclick={() => loadHistory(query)}>{t('common.retry')}</button>
    </ErrorBanner>
  {:else if revisions.length === 0}
    <p class="text-secondary">{t('wiki.no_revisions_hint')}</p>
  {:else}
    <div class="revision-list">
      {#each revisions as rev (rev.id)}
        <div class="revision-item" class:expanded={openId === rev.id}>
          <button class="revision-header" type="button" aria-expanded={openId === rev.id}
            disabled={restoring} onclick={() => viewRevision(rev.id)}>
            <span class="rev-version">v{rev.version}</span>
            <span class="rev-msg">{rev.message || t('wiki.noMessage')}</span>
            <span class="rev-date">{formatDate(rev.created_at)}</span>
            <span class="rev-arrow" aria-hidden="true">{openId === rev.id ? '▲' : '▼'}</span>
          </button>
          {#if openId === rev.id}
            <div class="revision-content">
              {#if previewError}<ErrorBanner message={previewError} />
              {:else if viewingRevision}
                {@const snapshot = viewingRevision}
                <pre class="rev-preview">{snapshot.content}</pre>
                <button class="btn-primary btn-sm" type="button" disabled={restoring} onclick={() => restoreRevision(snapshot)}>
                  {t('wiki.restore_version')}
                </button>
                <a class="btn-outline btn-sm" href={buildWikiHistoryHref(owner, repo, title, rev.id)}>
                  {t('wiki.open_revision')}
                </a>
              {:else}<LoadingState compact />{/if}
            </div>
          {/if}
        </div>
      {/each}
    </div>
    <Pagination {total} page={pageNumber} {perPage} onPageChange={(next) => { if (!restoring) pageNumber = next; }} />
  {/if}
</div>

<style>
  .text-secondary { color: var(--text-secondary); }

  .history-panel { margin-top: 8px; }
  .history-panel h3 { font-size: 16px; font-weight: 600; margin: 0 0 16px; }
  .revision-list { display: flex; flex-direction: column; gap: 6px; }
  .revision-item { border: 1px solid var(--border); border-radius: var(--radius); overflow: hidden; }
  .revision-item.expanded { border-color: var(--accent); }
  .revision-header {
    display: flex; align-items: center; gap: 12px; padding: 10px 14px;
    background: var(--bg-primary); border: none; width: 100%; text-align: left; cursor: pointer;
  }
  .revision-header:hover { background: var(--bg-secondary); }
  .rev-version { font-size: 12px; font-weight: 700; color: var(--accent); min-width: 30px; }
  .rev-msg { flex: 1; font-size: 13px; color: var(--text-primary); }
  .rev-date { font-size: 12px; color: var(--text-muted); white-space: nowrap; }
  .rev-arrow { font-size: 10px; color: var(--text-muted); }
  .revision-content { padding: 12px 14px; border-top: 1px solid var(--border); background: var(--bg-secondary); }
  .rev-preview {
    font-size: 12px; font-family: var(--font-mono); color: var(--text-secondary);
    max-height: 200px; overflow-y: auto; white-space: pre-wrap; word-break: break-all;
    background: var(--bg-primary); border: 1px solid var(--border); border-radius: var(--radius);
    padding: 10px; margin-bottom: 10px;
  }
  button:disabled { opacity: 0.6; cursor: not-allowed; }
</style>
