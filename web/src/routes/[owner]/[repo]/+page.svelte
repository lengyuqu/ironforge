<script lang="ts">
  // Repo overview page — orchestration layer: loads tree/branches/commits/
  // repo info in parallel, keeps the URL in sync with ref/path, and renders
  // the browser components. README detection probes common filenames.
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import LoadingState from '$lib/components/LoadingState.svelte';
  import { page } from '$app/state';
  import { goto } from '$app/navigation';
  import { repos } from '$lib/api/client.svelte';
  import { getRepoContext } from '$lib/stores/repoContext.svelte';
  import { isLoggedIn } from '$lib/stores/auth.svelte';
  import { createT } from '$lib/i18n';
  import { createLatest } from '$lib/utils/latest';
  import { toErrorMessage } from '$lib/utils/error';
  import { buildTreeHref, resolveRepoDocumentLink } from '$lib/utils/repoUrls';
  import type { Branch, RepoCommitEntry, RepoInfo, RepoTreeEntry } from '$lib/types/entities';
  import EmptyRepoGuide from '$lib/components/repo/EmptyRepoGuide.svelte';
  import RepoToolbar from '$lib/components/repo/RepoToolbar.svelte';
  import FileTreePanel from '$lib/components/repo/FileTreePanel.svelte';
  import RecentCommitsPanel from '$lib/components/repo/RecentCommitsPanel.svelte';
  import ReadmeSection from '$lib/components/repo/ReadmeSection.svelte';

  const t = createT();
  const repoCtx = getRepoContext();
  const dataLatest = createLatest();
  const readmeLatest = createLatest();

  let owner = $derived(page.params.owner!);
  let repo = $derived(page.params.repo!);
  let ref = $derived(page.url.searchParams.get('ref') || '');
  let path = $derived(page.url.searchParams.get('path') || '');
  let entries = $state<RepoTreeEntry[]>([]);
  let branches = $state<Branch[]>([]);
  let tags = $state<{ name: string }[]>([]);
  let commits = $state<RepoCommitEntry[]>([]);
  let repoInfo = $state<RepoInfo | null>(null);
  let readmeContent = $state<string | null>(null);
  let readmeLoading = $state(false);
  let loading = $state(true);
  let error = $state('');
  let currentRefLabel = $derived(
    ref.replace(/^refs\/(heads|tags)\//, '') || repoInfo?.default_branch || 'main'
  );

  function syncLocation(nextRef = ref, nextPath = path) {
    const normalizedPath = nextPath ? nextPath.replace(/\/+/g, '/') : '';
    void goto(buildTreeHref(owner, repo, nextRef, normalizedPath));
  }

  $effect(() => {
    void loadData();
  });

  async function loadData() {
    const reqOwner = owner;
    const reqRepo = repo;
    const reqRef = ref;
    const reqPath = path;
    readmeLatest.invalidate();
    const isCurrent = dataLatest.begin();
    loading = true;
    error = '';
    entries = [];
    commits = [];
    readmeContent = null;
    try {
      const [treeData, branchData, logData, repoData, tagData] = await Promise.allSettled([
        repos.tree(reqOwner, reqRepo, reqRef || undefined, reqPath || undefined),
        repos.branches(reqOwner, reqRepo),
        repos.log(reqOwner, reqRepo, reqRef || undefined, reqPath || undefined, { limit: 5 }),
        repos.get(reqOwner, reqRepo),
        repos.tags(reqOwner, reqRepo),
      ]);
      if (!isCurrent()) return;
      repoInfo = repoData.status === 'fulfilled' ? repoData.value : null;
      if (repoInfo) repoCtx?.setRepoInfo(repoInfo);
      branches = branchData.status === 'fulfilled'
        ? branchData.value.map((branch) => ({
          ...branch,
          is_default: branch.is_default || branch.name === repoInfo?.default_branch,
        }))
        : [];
      tags = tagData.status === 'fulfilled' ? tagData.value : [];
      if (treeData.status === 'rejected') throw treeData.reason;
      entries = treeData.value.entries || [];
      if (logData.status === 'fulfilled') commits = (logData.value.commits || []).slice(0, 5);

      // Load README when at root
      if (!reqPath) {
        void loadReadme();
      }
    } catch (e: unknown) {
      if (!isCurrent()) return;
      error = toErrorMessage(e, t('errors.load_failed', 'Load failed'));
    } finally {
      if (isCurrent()) {
        loading = false;
      }
    }
  }

  async function loadReadme() {
    const reqOwner = owner;
    const reqRepo = repo;
    const reqRef = ref;
    const reqEntries = entries;
    const isCurrent = readmeLatest.begin();
    readmeLoading = true;
    try {
      // Try common README filenames
      const readmeNames = ['README.md', 'README.markdown', 'README', 'readme.md', 'Readme.md'];
      for (const name of readmeNames) {
        const entry = reqEntries.find((e) => e.name === name);
        if (entry) {
          const data = await repos.blob(reqOwner, reqRepo, name, reqRef || undefined);
          if (!isCurrent()) return;
          readmeContent = data.content;
          break;
        }
      }
    } catch {
      // No README found — that's OK
    } finally {
      if (isCurrent()) {
        readmeLoading = false;
      }
    }
  }

  function navigateToPath(entryName: string) {
    const nextPath = path ? `${path}/${entryName}` : entryName;
    syncLocation(ref, nextPath);
  }

  function navigateUp() {
    const parts = path.split('/');
    parts.pop();
    syncLocation(ref, parts.join('/'));
  }

  function selectBranch(branchName: string) {
    syncLocation(branchName, path);
  }
</script>

<svelte:head>
  <title>{owner}/{repo} · IronForge</title>
</svelte:head>

{#if error}
  <ErrorBanner message={error} />
{/if}

{#if loading}
  <LoadingState />
{:else if !error && commits.length === 0 && entries.length === 0 && !branches.length && !tags.length}
  <!-- Empty repository — setup guidance -->
  <EmptyRepoGuide {owner} {repo} defaultBranch={repoInfo?.default_branch || 'main'} />
{:else if repoInfo || entries.length}
  <RepoToolbar
    {owner}
    {repo}
    {ref}
    {path}
    {branches}
    {tags}
    {currentRefLabel}
    canApplyPatch={isLoggedIn() && repoInfo?.viewer_can_write === true}
    onSelectBranch={selectBranch}
  />

  {#if !error}
    <div class="content-grid">
      <FileTreePanel
        {owner}
        {repo}
        {ref}
        {path}
        {entries}
        onNavigateTo={navigateToPath}
        onNavigateUp={navigateUp}
      />
      <RecentCommitsPanel {owner} {repo} {ref} {path} {commits} />
    </div>

    <!-- README rendering (at repo root) -->
    {#if !path}
      <ReadmeSection content={readmeContent} loading={readmeLoading} resolveLink={(href) => resolveRepoDocumentLink(href, owner, repo, ref)} />
    {/if}
  {/if}
{/if}

<style>
  .content-grid {
    display: grid;
    grid-template-columns: 1fr 320px;
    gap: 16px;
  }

  @media (max-width: 900px) {
    .content-grid { grid-template-columns: 1fr; }
  }
</style>
