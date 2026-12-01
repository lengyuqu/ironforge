<script lang="ts">
  import { onMount } from 'svelte';
  import { ApiError } from '$lib/api/_base.svelte';
  import { repos, type CommitOperation, type CommitOperationInput, type CommitOperationResult } from '$lib/api/repos';
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import Modal from '$lib/components/Modal.svelte';
  import { createT } from '$lib/i18n';
  import { toErrorMessage } from '$lib/utils/error';
  import { createLatest } from '$lib/utils/latest';

  const t = createT();
  const latest = createLatest();

  let { owner, repo, sha, parents, operation, onClose, onComplete }: {
    owner: string;
    repo: string;
    sha: string;
    parents: string[];
    operation: CommitOperation;
    onClose: () => void;
    onComplete: (result: CommitOperationResult) => void;
  } = $props();

  const title = $derived(operation === 'cherry-pick' ? t('commit.operation.cherry_pick') : t('commit.operation.revert'));
  const merge = $derived(parents.length > 1);
  let branches = $state<string[]>([]);
  let branch = $state('');
  let mainline = $state(0);
  let message = $state('');
  let plan = $state<CommitOperationInput | null>(null);
  let loading = $state(true);
  let busy = $state(false);
  let branchError = $state('');
  let error = $state('');
  let conflicts = $state<string[]>([]);
  const canPreview = $derived(!loading && !!branch && (!merge || mainline > 0));

  onMount(() => {
    void loadBranches();
    return latest.invalidate;
  });

  async function loadBranches() {
    const current = latest.begin();
    loading = true;
    branchError = '';
    try {
      const refs = await repos.branches(owner, repo, { signal: current.signal });
      if (current()) branches = refs.map((ref) => ref.name);
    } catch (e) {
      if (current()) branchError = toErrorMessage(e, t('errors.load_failed'));
    } finally {
      if (current()) loading = false;
    }
  }

  function clearPlan() {
    plan = null;
    error = '';
    conflicts = [];
  }

  function showError(e: unknown) {
    if (e instanceof ApiError && e.reason === 'REF_ADVANCED') {
      error = t('commit.operation.branch_moved');
      return;
    }
    if (e instanceof ApiError && e.reason === 'MERGE_CONFLICT') {
      const details = e.details as { paths?: unknown } | undefined;
      if (Array.isArray(details?.paths)) conflicts = details.paths.filter((path) => typeof path === 'string');
      error = t('commit.operation.conflict');
      return;
    }
    error = toErrorMessage(e, t('commit.operation.failed'));
  }

  async function run(dryRun: boolean) {
    if (busy || (dryRun ? !canPreview : !plan)) return;
    let input = plan;
    clearPlan();
    busy = true;
    const current = latest.begin();
    const options = { signal: current.signal };
    try {
      if (dryRun) {
        const selectedBranch = branch;
        const selectedMainline = mainline || undefined;
        const editedMessage = message.trim() || undefined;
        const tip = await repos.log(owner, repo, `refs/heads/${selectedBranch}`, undefined,
          { ...options, limit: 0, cache: 'no-store' });
        if (!current()) return;
        if (!tip.commit_sha) throw new Error(t('commit.operation.branch_missing'));
        input = { branch: selectedBranch, expected_sha: tip.commit_sha, mainline: selectedMainline, message: editedMessage };
      }
      if (!input) return;
      const result = await repos.commitOperation(owner, repo, sha, operation, { ...input, dry_run: dryRun }, options);
      if (!current()) return;
      if (result.dry_run) plan = input;
      else onComplete(result);
    } catch (e) {
      if (current()) showError(e);
    } finally {
      if (current()) busy = false;
    }
  }
</script>

<Modal open {title} {onClose} {busy} onSubmit={() => run(false)}
  submitLabel={t('commit.operation.create')} submitDisabled={!plan || busy}>
  {#if branchError}
    <ErrorBanner message={branchError}>
      <button class="btn-outline btn-sm" type="button" onclick={loadBranches}>{t('common.retry')}</button>
    </ErrorBanner>
  {:else if loading}
    <p role="status">{t('common.loading')}</p>
  {:else if !branches.length}
    <p>{t('commit.operation.no_branches')}</p>
  {/if}

  <label class="pick-field">
    {t('commit.operation.target')}
    <select value={branch} disabled={loading || busy || !branches.length}
      onchange={(event) => { branch = event.currentTarget.value; clearPlan(); }}>
      <option value="">{t('commit.operation.choose_branch')}</option>
      {#each branches as name (name)}<option value={name}>{name}</option>{/each}
    </select>
  </label>

  {#if merge}
    <label class="pick-field">
      {t('commit.operation.mainline')}
      <select value={String(mainline)} disabled={busy}
        onchange={(event) => { mainline = Number(event.currentTarget.value); clearPlan(); }}>
        <option value="0">{t('commit.operation.choose_parent')}</option>
        {#each parents as parent, i (i)}<option value={String(i + 1)}>{i + 1} · {parent.slice(0, 12)}</option>{/each}
      </select>
    </label>
  {/if}

  <label class="pick-field">
    {t('commit.operation.message')}
    <textarea rows="2" value={message} disabled={busy}
      oninput={(event) => { message = event.currentTarget.value; clearPlan(); }}></textarea>
  </label>

  {#if error}
    <ErrorBanner message={error}>
      {#if conflicts.length}
        <ul class="conflicts">{#each conflicts as path (path)}<li><code>{path}</code></li>{/each}</ul>
      {/if}
    </ErrorBanner>
  {/if}
  <button class="btn-outline" type="button" disabled={!canPreview || busy} onclick={() => run(true)}>
    {t('commit.operation.preview')}
  </button>
  {#if plan}
    <p class="plan" role="status">
      {t('commit.operation.ready', { branch: plan.branch })}
      <code title={plan.expected_sha}>{plan.expected_sha.slice(0, 12)}</code>
    </p>
  {:else if busy}
    <p class="plan" role="status">{t('common.loading')}</p>
  {/if}
</Modal>

<style>
  .pick-field { display: grid; gap: 6px; margin-bottom: 14px; min-width: 0; }
  .pick-field select, .pick-field textarea { width: 100%; min-width: 0; }
  .plan { margin: 10px 0 0; overflow-wrap: anywhere; }
  .conflicts { padding-inline-start: 20px; margin-bottom: 0; max-height: 8rem; overflow: auto; overflow-wrap: anywhere; }
</style>
