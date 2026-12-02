<script lang="ts">
  import { onDestroy } from 'svelte';
  import { pipelines, repos } from '$lib/api/client.svelte';
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import Modal from '$lib/components/Modal.svelte';
  import { createT } from '$lib/i18n';
  import { toErrorMessage } from '$lib/utils/error';
  import { createLatest } from '$lib/utils/latest';

  let { owner, repo, defaultBranch, onClose, onStarted }: {
    owner: string;
    repo: string;
    defaultBranch?: string;
    onClose: () => void;
    onStarted: (id: number) => void;
  } = $props();

  const t = createT();
  const latest = createLatest();
  const CUSTOM_REF = 'custom';
  let branches = $state<{ name: string }[]>([]);
  let tags = $state<{ name: string }[]>([]);
  let ref = $state('');
  let custom = $state('');
  let loading = $state(true);
  let refsError = $state('');
  let error = $state('');
  let submitting = $state(false);
  let mounted = true;

  onDestroy(() => { mounted = false; });

  $effect(() => {
    void loadRefs(owner, repo);
    return latest.invalidate;
  });

  async function loadRefs(reqOwner: string, reqRepo: string) {
    const isCurrent = latest.begin();
    loading = true;
    refsError = '';
    const options = { signal: isCurrent.signal };
    const [branchResult, tagResult] = await Promise.allSettled([
      repos.branches(reqOwner, reqRepo, options),
      repos.tags(reqOwner, reqRepo, options),
    ]);
    if (!isCurrent()) return;
    if (branchResult.status === 'fulfilled') branches = branchResult.value;
    if (tagResult.status === 'fulfilled') tags = tagResult.value;
    if (branchResult.status === 'rejected' || tagResult.status === 'rejected') refsError = t('pipeline.run.refs_failed');
    loading = false;
  }

  async function start() {
    if (submitting || (ref === CUSTOM_REF && !custom.trim())) return;
    submitting = true;
    error = '';
    try {
      const run = await pipelines.trigger(owner, repo, ref === CUSTOM_REF ? custom.trim() : ref || undefined);
      if (mounted) onStarted(run.id);
    } catch (e) {
      if (mounted) error = toErrorMessage(e, t('pipeline.run.failed'));
    } finally {
      if (mounted) submitting = false;
    }
  }
</script>

<Modal open title={t('pipeline.run.title')} {onClose} onSubmit={start} busy={submitting}
  submitDisabled={submitting || (ref === CUSTOM_REF && !custom.trim())}
  submitLabel={submitting ? t('common.loading') : t('pipeline.run.title')}>
  {#if error}<ErrorBanner message={error} />{/if}
  {#if refsError}<ErrorBanner message={refsError} />{/if}
  <label class="run-field" for="pipeline-ref">
    {t('pipeline.run.ref')}
    <select id="pipeline-ref" bind:value={ref} disabled={submitting}>
      <option value="">{defaultBranch ? t('pipeline.run.default_named', { branch: defaultBranch }) : t('pipeline.run.default_branch')}</option>
      {#if branches.length}
        <optgroup label={t('repo.browser.branches')}>
          {#each branches as branch (branch.name)}
            <option value={`refs/heads/${branch.name}`}>{branch.name}</option>
          {/each}
        </optgroup>
      {/if}
      {#if tags.length}
        <optgroup label={t('repo.browser.tags')}>
          {#each tags as tag (tag.name)}
            <option value={`refs/tags/${tag.name}`}>{tag.name}</option>
          {/each}
        </optgroup>
      {/if}
      <option value={CUSTOM_REF}>{t('pipeline.run.custom')}</option>
    </select>
  </label>
  {#if loading}<p class="muted" role="status">{t('common.loading')}</p>{/if}
  {#if ref === CUSTOM_REF}
    <label class="run-field" for="pipeline-custom-ref">
      {t('pipeline.run.custom')}
      <input id="pipeline-custom-ref" bind:value={custom} disabled={submitting} />
    </label>
  {/if}
</Modal>

<style>
  .run-field { display: grid; gap: 6px; }
  .run-field + .run-field { margin-top: 12px; }
  .muted { color: var(--text-secondary); font-size: 13px; }
</style>
