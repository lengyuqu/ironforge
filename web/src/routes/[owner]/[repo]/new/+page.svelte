<script lang="ts">
  import { goto } from '$app/navigation';
  import { page } from '$app/state';
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import FileEditor from '$lib/components/FileEditor.svelte';
  import LoadingState from '$lib/components/LoadingState.svelte';
  import { repos } from '$lib/api/client.svelte';
  import { createT } from '$lib/i18n';
  import { toErrorMessage } from '$lib/utils/error';
  import { createLatest } from '$lib/utils/latest';
  import { buildBlobHref, buildTreeHref, isBranchBrowseRef } from '$lib/utils/repoUrls';

  const t = createT();
  const latest = createLatest();

  let owner = $derived(page.params.owner!);
  let repo = $derived(page.params.repo!);
  let path = $derived(page.url.searchParams.get('path') || '');
  let ref = $derived(page.url.searchParams.get('ref') || '');
  let directory = $derived(path.slice(0, Math.max(0, path.lastIndexOf('/'))));
  let branch = $state('');
  let loading = $state(true);
  let error = $state('');

  $effect(() => {
    void loadBranch(owner, repo, ref);
  });

  async function loadBranch(reqOwner: string, reqRepo: string, reqRef: string) {
    const isCurrent = latest.begin();
    loading = true;
    error = '';
    try {
      if (!isBranchBrowseRef(reqRef)) throw new Error(t('repo.blob.edit_unavailable'));
      const resolved = reqRef || (await repos.get(reqOwner, reqRepo)).default_branch;
      if (!isCurrent()) return;
      if (!resolved) throw new Error(t('repo.editor.branch_required'));
      branch = reqRef ? resolved.replace(/^refs\/heads\//, '') : resolved;
    } catch (err) {
      if (isCurrent()) error = toErrorMessage(err, t('errors.load_failed'));
    } finally {
      if (isCurrent()) loading = false;
    }
  }

  async function saveFile(payload: { path: string; content: string; message: string; branch: string }) {
    const destinationRef = ref.startsWith('refs/heads/') ? `refs/heads/${payload.branch}` : payload.branch;
    const destination = buildBlobHref(owner, repo, destinationRef, payload.path);
    await repos.saveContent(owner, repo, payload.path, {
      branch: payload.branch,
      content: payload.content,
      message: payload.message,
    });
    await goto(destination);
  }
</script>

<svelte:head>
  <title>{t('repo.new_file')} · {owner}/{repo} · IronForge</title>
</svelte:head>

{#if loading}
  <LoadingState />
{:else if error}
  <ErrorBanner message={error} />
{:else}
  {#key buildTreeHref(owner, repo, branch, path)}
    <FileEditor
      {owner}
      {repo}
      mode="create"
      initialPath={path}
      {branch}
      cancelHref={buildTreeHref(owner, repo, ref || branch, directory)}
      onSave={saveFile}
    />
  {/key}
{/if}
