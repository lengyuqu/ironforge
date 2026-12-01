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
  import { toErrorMessage } from '$lib/utils/error';
  import { buildTreeHref, resolveRepoDocumentLink } from '$lib/utils/repoUrls';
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
  let queryRef = $derived(page.url.searchParams.get('ref') || '');
  let blameMode = $derived(page.url.searchParams.get('blame') === '1');

  let blobData = $state<BlobContent | null>(null);
  let ref = $state('');
  let loading = $state(true);
  let error = $state('');
  let loadKey = $state('');
  let viewMode = $state<'rendered' | 'source'>('rendered');
  let deleteOpen = $state(false);

  let isMarkdown = $derived(/\.(md|markdown)$/i.test(filePath));
  let isText = $derived(Boolean(blobData && !blobData.is_binary && blobData.encoding === 'utf-8'));
  let onTag = $derived(ref.startsWith('refs/tags/'));
  let canEdit = $derived(Boolean(!onTag && isText && blobData && blobData.size <= MAX_EDITABLE_SIZE));
  let lineCount = $derived(isText && blobData ? blobData.content.split('\n').length : 0);

  $effect(() => {
    const nextRef = queryRef;
    if (ref !== nextRef) ref = nextRef;

    const nextKey = `${owner}/${repo}/${filePath}/${nextRef}`;
    if (loadKey !== nextKey) {
      loadKey = nextKey;
      viewMode = 'rendered';
      deleteOpen = false;
      void loadBlob(nextRef);
    }
  });

  async function loadBlob(activeRef: string) {
    const reqOwner = owner;
    const reqRepo = repo;
    const reqPath = filePath;
    const isCurrent = latest.begin();
    loading = true;
    error = '';
    try {
      const data = await repos.blob(reqOwner, reqRepo, reqPath, activeRef || undefined);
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

  // Blame lives in the URL so the view is shareable; toggling it must not
  // reload the blob, so it stays out of loadKey.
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
    canDelete={!onTag}
    {viewMode}
    sha={blobData.sha}
    blameActive={blameMode}
    onToggleBlame={toggleBlame}
    onToggleView={() => (viewMode = viewMode === 'rendered' ? 'source' : 'rendered')}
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
    <BlobBlameView {owner} {repo} {ref} {filePath} />
  {:else}
    <BlobContentView blob={blobData} {filePath} {isText} {isMarkdown} {viewMode}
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
