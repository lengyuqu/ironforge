<script lang="ts">
  import LoadingState from '$lib/components/LoadingState.svelte';
  import { goto } from '$app/navigation';
  import { page } from '$app/state';
  import { isAuthReady, isLoggedIn } from '$lib/stores/auth.svelte';
  import FileEditor from '$lib/components/FileEditor.svelte';
  import { repos } from '$lib/api/client.svelte';
  import { createT } from '$lib/i18n';
  import { createLatest } from '$lib/utils/latest';
  import { buildBlobHref, isBranchBrowseRef } from '$lib/utils/repoUrls';

  const t = createT();
  const latest = createLatest();
  const MAX_EDITABLE_SIZE = 1024 * 1024;

  type BlobData = {
    content: string;
    size: number;
    name?: string;
    sha: string;
    encoding?: string;
    is_binary?: boolean;
  };

  let owner = $derived(page.params.owner!);
  let repo = $derived(page.params.repo!);
  let path = $derived(page.params.path!);
  let ref = $derived(page.url.searchParams.get('ref') || '');
  let branch = $state('');

  let blobData = $state<BlobData | null>(null);
  let loading = $state(true);
  let error = $state('');

  // F-003: Auth guard
  $effect(() => {
    if (!isAuthReady()) return;
    if (!isLoggedIn()) {
      goto('/login');
    }
  });

  let disabledReason = $derived(
    blobData?.is_binary
      ? t('repo.blob.binary_file')
      : blobData && blobData.size > MAX_EDITABLE_SIZE
        ? t('repo.blob.large_file')
        : '',
  );

  $effect(() => {
    void loadBlob();
  });

  async function loadBlob() {
    const reqOwner = owner;
    const reqRepo = repo;
    const reqPath = path;
    const reqRef = ref;
    const isCurrent = latest.begin();
    loading = true;
    error = '';
    blobData = null;
    try {
      if (!isBranchBrowseRef(reqRef)) throw new Error(t('repo.blob.edit_unavailable'));
      const resolved = reqRef || (await repos.get(reqOwner, reqRepo)).default_branch;
      if (!isCurrent()) return;
      if (!resolved) throw new Error(t('repo.editor.branch_required'));
      const data = await repos.blob(reqOwner, reqRepo, reqPath, resolved);
      if (!isCurrent()) return;
      branch = reqRef ? resolved.replace(/^refs\/heads\//, '') : resolved;
      blobData = data;
    } catch (err) {
      if (!isCurrent()) return;
      error = err instanceof Error ? err.message : String(err);
    } finally {
      if (isCurrent()) {
        loading = false;
      }
    }
  }

  async function saveFile(payload: { path: string; content: string; message: string; branch: string; sha?: string }) {
    const destinationRef = ref.startsWith('refs/heads/') ? `refs/heads/${payload.branch}` : payload.branch;
    const destination = buildBlobHref(owner, repo, destinationRef, path);
    await repos.saveContent(owner, repo, path, {
      branch: payload.branch,
      content: payload.content,
      message: payload.message,
      sha: payload.sha,
    });
    await goto(destination);
  }
</script>

<svelte:head>
  <title>{t('repo.edit_file')} · {path} · IronForge</title>
</svelte:head>

{#if loading}
  <LoadingState />
{:else if error}
  <div class="editor-error">{error}</div>
{:else if blobData}
  <FileEditor
    {owner}
    {repo}
    mode="edit"
    initialPath={path}
    initialContent={blobData.content}
    initialSha={blobData.sha}
    {branch}
    cancelHref={buildBlobHref(owner, repo, ref || branch, path)}
    {disabledReason}
    onSave={saveFile}
  />
{/if}

<style>
  .editor-error {
    max-width: 900px;
    margin: 0 auto;
    padding: 32px 24px;
    color: var(--text-secondary);
  }

  .editor-error {
    color: var(--red);
  }
</style>
