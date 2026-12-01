<script lang="ts">
  // Blob viewer page — orchestration layer: loads the file content for the
  // current ref/path, keeps the URL ref in sync, and owns the view-mode and
  // delete-panel visibility state.
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import LoadingState from '$lib/components/LoadingState.svelte';
  import { goto } from '$app/navigation';
  import { page } from '$app/state';
  import { repos } from '$lib/api/client.svelte';
  import { createT } from '$lib/i18n';
  import { createLatest } from '$lib/utils/latest';
  import { splitSourceLines } from '$lib/utils/editorFile';
  import { toErrorMessage } from '$lib/utils/error';
  import {
    buildFileLineHash, buildTreeHref, isBranchBrowseRef, parseFileLineHash, resolveRepoDocumentLink,
  } from '$lib/utils/repoUrls';
  import type { BlobContent } from '$lib/types/entities';
  import BlobBreadcrumb from '$lib/components/repo/BlobBreadcrumb.svelte';
  import BlobFileHeader from '$lib/components/repo/BlobFileHeader.svelte';
  import BlobDeletePanel from '$lib/components/repo/BlobDeletePanel.svelte';
  import BlobContentView from '$lib/components/repo/BlobContentView.svelte';
  import BlobBlameView from '$lib/components/repo/BlobBlameView.svelte';

  const t = createT();
  const latest = createLatest();
  const MAX_EDITABLE_SIZE = 1024 * 1024;

  let owner = $derived(page.params.owner!);
  let repo = $derived(page.params.repo!);
  let filePath = $derived(page.params.path!);
  let ref = $derived(page.url.searchParams.get('ref') || '');
  let blameMode = $derived(page.url.searchParams.get('blame') === '1');

  let blobData = $state<BlobContent | null>(null);
  let loading = $state(true);
  let error = $state('');
  let preferredView = $state<'rendered' | 'source'>('rendered');
  let deleteOpen = $state(false);

  let isMarkdown = $derived(/\.(md|markdown)$/i.test(filePath));
  let isText = $derived(Boolean(blobData && !blobData.is_binary && blobData.encoding === 'utf-8'));
  let onBranch = $derived(isBranchBrowseRef(ref));
  let canEdit = $derived(Boolean(onBranch && isText && blobData && blobData.size <= MAX_EDITABLE_SIZE));
  let lineCount = $derived(isText && blobData ? splitSourceLines(blobData.content).length : 0);
  const selectedLines = $derived.by(() => {
    const range = parseFileLineHash(page.url.hash);
    return !blameMode && range && range.end <= lineCount ? range : null;
  });
  const viewMode = $derived(selectedLines ? 'source' : preferredView);

  $effect(() => {
    preferredView = 'rendered';
    deleteOpen = false;
    void loadBlob(owner, repo, filePath, ref);
    return () => latest.invalidate();
  });

  async function loadBlob(reqOwner: string, reqRepo: string, reqPath: string, activeRef: string) {
    const isCurrent = latest.begin();
    loading = true;
    error = '';
    blobData = null;
    try {
      const data = await repos.blob(reqOwner, reqRepo, reqPath, activeRef || undefined, { signal: isCurrent.signal });
      if (!isCurrent()) return;
      blobData = data;
    } catch (e: unknown) {
      if (!isCurrent()) return;
      error = toErrorMessage(e, t('errors.load_failed', 'Load failed'));
    } finally {
      if (isCurrent()) {
        loading = false;
      }
    }
  }

  function selectLine(event: MouseEvent, line: number) {
    if (event.metaKey || event.ctrlKey || event.altKey) return;
    event.preventDefault();
    const anchor = event.shiftKey ? selectedLines?.start ?? line : line;
    const hash = buildFileLineHash({ start: Math.min(anchor, line), end: Math.max(anchor, line) });
    void goto(`${page.url.pathname}${page.url.search}${hash}`, { noScroll: true, keepFocus: true });
  }

  function toggleView() {
    preferredView = viewMode === 'rendered' ? 'source' : 'rendered';
    if (preferredView === 'rendered' && selectedLines) {
      void goto(`${page.url.pathname}${page.url.search}`, { replaceState: true, noScroll: true, keepFocus: true });
    }
  }

  function toggleBlame() {
    const url = new URL(page.url);
    if (blameMode) url.searchParams.delete('blame');
    else url.searchParams.set('blame', '1');
    goto(`${url.pathname}${url.search}`, { replaceState: true, noScroll: true, keepFocus: true });
  }

  function handleDeleted() {
    goto(buildTreeHref(owner, repo, ref, ''));
  }
</script>

<svelte:head>
  <title>{filePath} · {owner}/{repo} · IronForge</title>
</svelte:head>

{#if error}
  <ErrorBanner message={error} />
{/if}

{#if loading}
  <LoadingState />
{:else if blobData}
  <BlobBreadcrumb {owner} {repo} {ref} {filePath} />

  <BlobFileHeader
    {owner}
    {repo}
    {ref}
    {filePath}
    {isText}
    {isMarkdown}
    {lineCount}
    size={blobData.size}
    {canEdit}
    canDelete={onBranch}
    {viewMode}
    sha={blobData.sha}
    commitSha={blobData.commit_sha}
    lineHash={selectedLines ? buildFileLineHash(selectedLines) : ''}
    blameActive={blameMode}
    onToggleBlame={toggleBlame}
    onToggleView={toggleView}
    onToggleDelete={() => (deleteOpen = !deleteOpen)}
  />

  {#if blobData.is_binary}
    <div class="warning-banner">{t('repo.blob.binary_file')}</div>
  {:else if blobData.size > MAX_EDITABLE_SIZE}
    <div class="warning-banner">{t('repo.blob.large_file')}</div>
  {/if}

  {#if deleteOpen && blobData.sha}
    <BlobDeletePanel
      {owner}
      {repo}
      ref={ref.replace(/^refs\/heads\//, '')}
      {filePath}
      sha={blobData.sha}
      onClose={() => (deleteOpen = false)}
      onDeleted={handleDeleted}
    />
  {/if}

  {#if blameMode && isText}
    <BlobBlameView {owner} {repo} ref={blobData.commit_sha || ref} {filePath} />
  {:else}
    <BlobContentView blob={blobData} {filePath} {isText} {isMarkdown} {viewMode}
      {selectedLines} onSelectLine={selectLine}
      resolveLink={(href) => resolveRepoDocumentLink(href, owner, repo, ref, filePath)} />
  {/if}
{/if}

<style>
  .warning-banner {
    border: 1px solid color-mix(in srgb, var(--yellow-dim) 35%, transparent);
    border-bottom: none;
    background: color-mix(in srgb, var(--yellow-dim) 11%, transparent);
    padding: 10px 16px;
    font-size: 13px;
  }
</style>
