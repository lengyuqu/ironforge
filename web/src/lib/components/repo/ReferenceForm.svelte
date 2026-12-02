<script lang="ts">
  import { onMount } from 'svelte';
  import { ApiError } from '$lib/api/_base.svelte';
  import { repos } from '$lib/api/repos';
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import Modal from '$lib/components/Modal.svelte';
  import { createT } from '$lib/i18n';
  import { toErrorMessage } from '$lib/utils/error';
  import { isCommitRef } from '$lib/utils/repoUrls';

  let { owner, repo, kind, previous, defaultBranch, onClose, onSaved }: {
    owner: string;
    repo: string;
    kind: 'branch' | 'tag';
    previous?: string;
    defaultBranch?: string;
    onClose: () => void;
    onSaved: () => void;
  } = $props();

  const t = createT();
  const sourceId = $props.id();
  let name = $state('');
  let source = $state('');
  let commit = $state('');
  let branches = $state<string[]>([]);
  let tags = $state<string[]>([]);
  let loading = $state(false);
  let sourcesError = $state('');
  let error = $state('');
  let busy = $state(false);
  let preview = $state<{ name: string; sha: string } | null>(null);
  const confirmedPreview = $derived(preview?.name === name.trim() ? preview : null);
  const title = $derived(t(previous ? 'repo.refs.rename_branch' : kind === 'branch' ? 'repo.refs.create_branch' : 'repo.refs.create_tag'));
  const submitLabel = $derived(previous ? t(confirmedPreview ? 'repo.refs.rename_branch' : 'repo.refs.preview_rename') : title);
  const start = $derived(source === 'commit' ? commit.trim() : source);
  const canSubmit = $derived(Boolean(name.trim() && (
    previous ? previous !== name.trim() : start && (source !== 'commit' || isCommitRef(start))
  )));

  onMount(() => {
    const abort = new AbortController();
    if (!previous) void loadSources(abort.signal);
    return () => abort.abort();
  });

  async function loadSources(signal: AbortSignal) {
    loading = true;
    const results = await Promise.allSettled([
      repos.branches(owner, repo, { signal }),
      repos.tags(owner, repo, { signal }),
    ]);
    if (signal.aborted) return;
    const [heads, labels] = results;
    if (heads.status === 'fulfilled') branches = heads.value.map(({ name }) => name);
    if (labels.status === 'fulfilled') tags = labels.value.map(({ name }) => name);
    const preferred = defaultBranch && branches.includes(defaultBranch) ? defaultBranch : branches[0];
    source = preferred ? `refs/heads/${preferred}` : tags.length ? `refs/tags/${tags[0]}` : 'commit';
    if (results.some((entry) => entry.status === 'rejected')) sourcesError = t('repo.refs.source_load_failed');
    loading = false;
  }

  async function submit() {
    if (!canSubmit || busy || loading) return;
    const target = name.trim();
    busy = true;
    error = '';
    try {
      if (previous && !confirmedPreview) {
        const result = await repos.renameBranch(owner, repo, previous, target);
        if (!result.dry_run || result.name !== target || !isCommitRef(result.sha)) {
          throw new Error(t('repo.refs.invalid_change_preview'));
        }
        preview = { name: result.name, sha: result.sha };
        return;
      }
      if (previous) await repos.renameBranch(owner, repo, previous, target, confirmedPreview?.sha);
      else await repos.createReference(owner, repo, kind, target, start);
      onSaved();
    } catch (e) {
      if (e instanceof ApiError && e.reason === 'REF_ADVANCED') {
        preview = null;
        error = t('repo.refs.reference_moved');
      } else {
        error = toErrorMessage(e, t('repo.refs.save_failed'));
      }
    } finally {
      busy = false;
    }
  }
</script>

<Modal open {title} {onClose} {submitLabel} {busy}
  submitDisabled={!canSubmit || loading} onSubmit={submit}>
  {#if error}<ErrorBanner message={error} />{/if}
  <label>
    <span>{t(previous ? 'repo.refs.new_branch_name' : kind === 'branch' ? 'repo.refs.branch_name' : 'repo.refs.tag_name')}</span>
    <input type="text" bind:value={name} maxlength="1024" disabled={busy} autocomplete="off"
      oninput={() => { preview = null; }} />
  </label>
  {#if previous}
    {#if confirmedPreview}
      <p role="status">{t('repo.refs.rename_preview', { branch: previous, target: confirmedPreview.name, sha: confirmedPreview.sha.slice(0, 12) })}</p>
    {/if}
  {:else}
    {#if sourcesError}<p role="status">{sourcesError}</p>{/if}
    <label for={sourceId}>
      <span>{t('repo.refs.source_ref')}</span>
      <select id={sourceId} value={source} disabled={busy || loading}
        onchange={(event) => { source = event.currentTarget.value; }}>
        <option value="" disabled>{t(loading ? 'common.loading' : 'repo.refs.choose_source')}</option>
        {#if branches.length}
          <optgroup label={t('repo.browser.branches')}>
            {#each branches as branch (branch)}<option value={`refs/heads/${branch}`}>{branch}</option>{/each}
          </optgroup>
        {/if}
        {#if tags.length}
          <optgroup label={t('repo.browser.tags')}>
            {#each tags as tag (tag)}<option value={`refs/tags/${tag}`}>{tag}</option>{/each}
          </optgroup>
        {/if}
        <option value="commit">{t('repo.refs.commit_id')}</option>
      </select>
    </label>
    {#if source === 'commit'}
      <label>
        <span>{t('repo.refs.commit_id')}</span>
        <input type="text" bind:value={commit} maxlength="64" disabled={busy} autocomplete="off" />
      </label>
    {/if}
  {/if}
</Modal>

<style>
  label { display: grid; gap: 6px; margin-bottom: 12px; }
  select, input { width: 100%; min-width: 0; }
  p { overflow-wrap: anywhere; }
</style>
