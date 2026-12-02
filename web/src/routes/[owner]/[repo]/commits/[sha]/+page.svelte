<script lang="ts">
  // Commit status page — orchestration layer: loads the combined status,
  // status list, commit info (via log lookup) and GPG signature.
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import LoadingState from '$lib/components/LoadingState.svelte';
  import { page } from '$app/state';
  import { repos } from '$lib/api/client.svelte';
  import type { CommitOperation, CommitOperationResult } from '$lib/api/repos';
  import { createT } from '$lib/i18n';
  import { createLatest } from '$lib/utils/latest';
  import { toErrorMessage } from '$lib/utils/error';
  import { buildCommitHref, isCommitRef } from '$lib/utils/repoUrls';
  import { isLoggedIn } from '$lib/stores/auth.svelte';
  import { getRepoContext } from '$lib/stores/repoContext.svelte';
  import type { CombinedCommitStatus, CommitStatus, RepoCommitEntry } from '$lib/types/entities';
  import CommitInfoCard from '$lib/components/repo/CommitInfoCard.svelte';
  import CommitChanges from '$lib/components/repo/CommitChanges.svelte';
  import CommitOperationDialog from '$lib/components/repo/CommitOperationDialog.svelte';
  import StatusChecksPanel from '$lib/components/repo/StatusChecksPanel.svelte';

  const t = createT();
  const latest = createLatest();
  const repoContext = getRepoContext();

  let owner = $derived(page.params.owner!);
  let repo = $derived(page.params.repo!);
  let sha = $derived(page.params.sha!);

  let loading = $state(true);
  let error = $state('');
  let commitInfo = $state<RepoCommitEntry | null>(null);
  let combinedStatus = $state<CombinedCommitStatus | null>(null);
  let statuses = $state<CommitStatus[]>([]);
  let gpgSignature = $state<Awaited<ReturnType<typeof repos.commitSignature>> | null>(null);
  let operation = $state<CommitOperation | null>(null);
  let operationResult = $state<CommitOperationResult | null>(null);
  const canOperate = $derived(isLoggedIn() && repoContext?.repoInfo?.viewer_can_write
    && commitInfo?.parents !== undefined && isCommitRef(commitInfo.sha)
    && commitInfo.sha.startsWith(sha.toLowerCase()));

  $effect(() => {
    if (owner && repo && sha) void loadData();
    return latest.invalidate;
  });

  async function loadData() {
    const reqOwner = owner;
    const reqRepo = repo;
    const reqSha = sha;
    const isCurrent = latest.begin();
    loading = true;
    error = '';
    commitInfo = null;
    combinedStatus = null;
    statuses = [];
    gpgSignature = null;
    operation = null;
    operationResult = null;

    try {
      const [combinedResult, statusesResult] = await Promise.all([
        repos.getCombinedStatus(reqOwner, reqRepo, reqSha),
        repos.listCommitStatuses(reqOwner, reqRepo, reqSha)
      ]);
      if (!isCurrent()) return;

      combinedStatus = combinedResult;
      statuses = statusesResult;

      // Try to get commit info from log
      try {
        const logResult = await repos.log(reqOwner, reqRepo, reqSha, undefined, { limit: 1, signal: isCurrent.signal });
        if (!isCurrent()) return;
        if (logResult.commits && logResult.commits.length > 0) {
          const commit = logResult.commits.find(
            (c) => c.sha.startsWith(reqSha) || reqSha.startsWith(c.sha)
          );
          if (commit) {
            commitInfo = commit;
          } else {
            // Use the first commit if exact match not found
            commitInfo = logResult.commits[0];
          }
        }
      } catch (logErr) {
        if (!isCurrent()) return;
        // Log endpoint might not support querying by sha, that's okay
        console.warn('Could not fetch commit info from log:', logErr);
      }

      // Fetch GPG signature
      try {
        const sig = await repos.commitSignature(reqOwner, reqRepo, reqSha);
        if (!isCurrent()) return;
        gpgSignature = sig;
      } catch {
        if (!isCurrent()) return;
        /* GPG not available */
      }

      // If we couldn't get commit info, create a minimal version from sha
      if (!commitInfo) {
        commitInfo = {
          sha: reqSha,
          message: reqSha,
          author: 'Unknown',
          date: new Date().toISOString()
        };
      }
    } catch (e: unknown) {
      if (!isCurrent()) return;
      error = toErrorMessage(e, t('errors.load_failed', 'Load failed'));
      console.error('Error loading commit status:', e);
    } finally {
      if (isCurrent()) {
        loading = false;
      }
    }
  }

  function onCommitCreated(result: CommitOperationResult) {
    operation = null;
    operationResult = result;
  }
</script>

<svelte:head>
  <title>{sha.slice(0, 7)} · {owner}/{repo} · IronForge</title>
</svelte:head>

<div class="commit-status-page">
  {#if loading}
    <LoadingState />
  {:else if error}
    <ErrorBanner message={error}>
      <button class="btn btn-sm" onclick={() => loadData()}>{t('common.retry')}</button>
    </ErrorBanner>
  {:else if commitInfo}
    <CommitInfoCard commit={commitInfo} gpgSignature={gpgSignature} />
    {#if canOperate}
      <div class="commit-actions">
        <button class="btn-outline" type="button" onclick={() => (operation = 'cherry-pick')}>{t('commit.operation.cherry_pick')}</button>
        <button class="btn-outline" type="button" onclick={() => (operation = 'revert')}>{t('commit.operation.revert')}</button>
      </div>
      {#if operation && commitInfo.parents}
        <CommitOperationDialog {owner} {repo} sha={commitInfo.sha} parents={commitInfo.parents} {operation}
          onClose={() => (operation = null)} onComplete={onCommitCreated} />
      {/if}
    {/if}
    {#if operationResult}
      <p class="commit-operation-result surface" role="status">
        {t('commit.operation.completed', { branch: operationResult.branch })}
        <a href={buildCommitHref(owner, repo, '', operationResult.commit_sha)}>{t('commit.operation.view_commit')}</a>
      </p>
    {/if}
    <StatusChecksPanel combined={combinedStatus} {statuses} />
    {#if commitInfo.parents}
      <CommitChanges {owner} {repo} sha={commitInfo.sha} parents={commitInfo.parents} />
    {/if}
  {/if}
</div>

<style>
  .commit-status-page {
    color: var(--text-primary);
  }
  .commit-actions { display: flex; flex-wrap: wrap; gap: 8px; margin-bottom: 16px; }
  .commit-operation-result { padding: 12px; margin-bottom: 16px; overflow-wrap: anywhere; }
</style>
