<script lang="ts">
  import { page } from '$app/state';
  import { ApiError } from '$lib/api/_base.svelte';
  import { repos, type ApplyPatchInput, type PatchChange } from '$lib/api/repos';
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import { createT } from '$lib/i18n';
  import { isAuthReady, isLoggedIn } from '$lib/stores/auth.svelte';
  import { getRepoContext } from '$lib/stores/repoContext.svelte';
  import { toErrorMessage } from '$lib/utils/error';
  import { createLatest } from '$lib/utils/latest';
  import { buildCommitHref, isCommitRef } from '$lib/utils/repoUrls';

  const t = createT();
  const context = getRepoContext();
  const latest = createLatest();
  const maxBytes = 1024 * 1024;
  const owner = $derived(page.params.owner!);
  const repo = $derived(page.params.repo!);
  const canWrite = $derived(isLoggedIn() && context?.repoInfo?.viewer_can_write === true);
  let branches = $state<string[]>([]);
  let branch = $state('');
  let patch = $state('');
  let message = $state('');
  let loading = $state(true);
  let busy = $state(false);
  let error = $state('');
  let branchError = $state('');
  let conflicts = $state<string[]>([]);
  let plan = $state<{ input: ApplyPatchInput; changes: PatchChange[] } | null>(null);
  let commit = $state('');
  const tooLarge = $derived(new TextEncoder().encode(patch).length > maxBytes);
  const canPreview = $derived(canWrite && !loading && !branchError && !busy && !!branch && !!patch.trim() && !tooLarge);

  $effect(() => {
    if (!canWrite) return;
    branch = '';
    patch = '';
    message = '';
    commit = '';
    busy = false;
    resetPreview();
    void loadBranches(owner, repo);
    return latest.invalidate;
  });

  async function loadBranches(owner: string, repo: string) {
    const current = latest.begin();
    loading = true;
    branches = [];
    branchError = '';
    try {
      const result = await repos.branches(owner, repo, { signal: current.signal });
      if (current()) branches = result.map(({ name }) => name);
    } catch (e) {
      if (current()) branchError = toErrorMessage(e, t('errors.load_failed'));
    } finally {
      if (current()) loading = false;
    }
  }

  function resetPreview() {
    plan = null;
    error = '';
    conflicts = [];
  }

  async function readFile(event: Event & { currentTarget: HTMLInputElement }) {
    const file = event.currentTarget.files?.[0];
    event.currentTarget.value = '';
    if (!file || busy) return;
    resetPreview();
    const current = latest.begin();
    busy = true;
    try {
      if (file.size > maxBytes) throw new Error(t('repo.patch.too_large'));
      const content = new TextDecoder('utf-8', { fatal: true }).decode(await file.arrayBuffer());
      if (current()) patch = content;
    } catch (e) {
      if (current()) error = file.size > maxBytes ? toErrorMessage(e) : t('repo.patch.file_error');
    } finally {
      if (current()) busy = false;
    }
  }

  async function run(dryRun: boolean) {
    if (!canWrite || busy || (dryRun ? !canPreview : !plan)) return;
    let input = plan?.input;
    const requestOwner = owner;
    const requestRepo = repo;
    resetPreview();
    commit = '';
    busy = true;
    const current = latest.begin();
    try {
      if (dryRun) {
        const target = branch;
        const tip = await repos.log(requestOwner, requestRepo, `refs/heads/${target}`, undefined,
          { limit: 0, cache: 'no-store', signal: current.signal });
        if (!current() || !canWrite) return;
        if (!tip.commit_sha || !isCommitRef(tip.commit_sha)) throw new Error(t('commit.operation.branch_missing'));
        input = { branch: target, expected_sha: tip.commit_sha, patch, message: message.trim() || undefined };
      }
      if (!input) return;
      const result = await repos.applyPatch(requestOwner, requestRepo, input, dryRun, current.signal);
      if (!current()) return;
      if (result.dry_run !== dryRun || result.branch !== input.branch || result.tip_before !== input.expected_sha) {
        throw new Error(t('repo.patch.unexpected_result'));
      }
      if (result.dry_run) plan = { input, changes: result.changes };
      else commit = result.commit_sha;
    } catch (e) {
      if (!current()) return;
      error = e instanceof ApiError && e.reason === 'REF_ADVANCED'
        ? t('commit.operation.branch_moved') : toErrorMessage(e, t('commit.operation.failed'));
      if (e instanceof ApiError && e.reason === 'PATCH_CONFLICT') {
        const details = e.details as { paths?: unknown } | undefined;
        if (Array.isArray(details?.paths)) conflicts = details.paths.filter((path) => typeof path === 'string');
      }
    } finally {
      if (current()) busy = false;
    }
  }
</script>

<svelte:head><title>{t('repo.patch.title')} · {owner}/{repo} · IronForge</title></svelte:head>

<section class="patch-page" aria-labelledby="patch-title">
  <h1 id="patch-title">{t('repo.patch.title')}</h1>
  {#if !isAuthReady()}
    <p role="status">{t('common.loading')}</p>
  {:else if !canWrite}
    <ErrorBanner message={t('repo.patch.requires_write')} />
  {:else}
    {#if branchError}
      <ErrorBanner message={branchError}>
        <button type="button" class="btn-outline btn-sm" onclick={() => loadBranches(owner, repo)}>{t('common.retry')}</button>
      </ErrorBanner>
    {:else if !loading && !branches.length}
      <p>{t('commit.operation.no_branches')}</p>
    {/if}

    <form class="patch-form" onsubmit={(event) => { event.preventDefault(); void run(true); }}>
      <div class="field">
        <label for="patch-branch">{t('commit.operation.target')}</label>
        <select id="patch-branch" bind:value={branch} onchange={resetPreview} disabled={loading || busy}>
          <option value="">{t('commit.operation.choose_branch')}</option>
          {#each branches as name (name)}<option value={name}>{name}</option>{/each}
        </select>
      </div>
      <div class="field">
        <label for="patch-file">{t('repo.patch.choose_file')}</label>
        <input id="patch-file" type="file" accept=".patch,.diff,text/plain" onchange={readFile} disabled={loading || busy} />
      </div>
      <div class="field">
        <label for="patch-diff">{t('repo.patch.diff')}</label>
        <textarea id="patch-diff" rows="12" spellcheck="false" bind:value={patch} oninput={resetPreview} disabled={busy}></textarea>
      </div>
      <div class="field">
        <label for="patch-message">{t('commit.operation.message')}</label>
        <textarea id="patch-message" rows="2" bind:value={message} oninput={resetPreview} disabled={busy}></textarea>
      </div>
      {#if tooLarge}<p role="alert">{t('repo.patch.too_large')}</p>{/if}
      <div><button type="submit" class="btn-outline" disabled={!canPreview}>{t('repo.patch.preview')}</button></div>
    </form>

    {#if busy}<p role="status">{t('common.loading')}</p>{/if}
    {#if error}<ErrorBanner message={error} />{/if}
    {#if conflicts.length}<ul>{#each conflicts as path}<li><code>{path}</code></li>{/each}</ul>{/if}

    {#if plan}
      <section class="patch-preview surface" aria-labelledby="patch-preview-title">
        <h2 id="patch-preview-title">{t('repo.patch.preview_title')}</h2>
        <p>{t('repo.patch.preview_base', { branch: plan.input.branch, sha: plan.input.expected_sha.slice(0, 12) })}</p>
        <ul>
          {#each plan.changes as change}
            <li><span>{t(`repo.patch.status.${change.status}`)}</span> <code>{change.path}</code></li>
          {/each}
        </ul>
        <button type="button" class="btn-primary" disabled={!canWrite || busy} onclick={() => run(false)}>{t('repo.patch.apply')}</button>
      </section>
    {/if}
    {#if commit}
      <p role="status">{t('repo.patch.created')} <a href={buildCommitHref(owner, repo, '', commit)}>{commit.slice(0, 12)}</a></p>
    {/if}
  {/if}
</section>

<style>
  .patch-page { max-width: 880px; }
  .patch-form, .field { display: grid; gap: 8px; }
  .patch-form { gap: 16px; margin-bottom: 16px; }
  textarea, select, input { width: 100%; min-width: 0; }
  textarea[rows='12'] { font-family: var(--font-mono); }
  .patch-preview { padding: 16px; overflow-wrap: anywhere; }
  .patch-preview ul { max-height: 260px; overflow: auto; }
  h2 { margin: 0; }
</style>
