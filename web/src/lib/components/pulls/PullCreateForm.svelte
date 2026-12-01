<script lang="ts">
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import PrDiffView from './PrDiffView.svelte';
  import { milestones, pulls, repos } from '$lib/api/client.svelte';
  import type { BranchComparison } from '$lib/api/pulls';
  import { tick } from 'svelte';
  import { toErrorMessage } from '$lib/utils/error';
  import { createLatest } from '$lib/utils/latest';
  import { buildCommitHref } from '$lib/utils/repoUrls';
  import { useUnsavedChangesGuard } from '$lib/utils/unsavedChanges.svelte';
  import { createT } from '$lib/i18n';
  import type { Milestone } from '$lib/types/entities';

  const t = createT();

  let {
    owner,
    repo,
    defaultBranch,
    onCreated,
    onCancel,
  }: {
    owner: string;
    repo: string;
    defaultBranch?: string;
    onCreated: (number: number) => void | Promise<void>;
    onCancel: () => void;
  } = $props();

  // Q6.3: Client-side form validation
  const MAX_TITLE_LEN = 255;
  const MAX_BODY_LEN = 65536;

  let newTitle = $state('');
  let newBody = $state('');
  let baselineBody = $state('');
  let newHead = $state('');
  let baseChoice = $state('');
  let newDraft = $state(false);
  let newMilestone = $state<number | ''>('');
  let branches = $state<{ name: string; is_default: boolean }[]>([]);
  let newBase = $derived(baseChoice || branches.find((branch) => branch.name === defaultBranch)?.name
    || branches.find((branch) => branch.is_default)?.name || branches[0]?.name || '');
  let milestoneOptions = $state<Milestone[]>([]);
  let templateLoaded = $state(false);
  let submitting = $state(false);
  let error = $state('');
  let comparison = $state<BranchComparison | null>(null);
  let comparing = $state(false);
  let compareError = $state('');
  const comparisonLatest = createLatest();
  let comparisonScope = $derived(JSON.stringify([owner, repo, newBase, newHead]));

  const dirty = $derived(newTitle.trim() !== '' || newBody !== baselineBody);
  const guard = useUnsavedChangesGuard(() => dirty);

  let titleError = $derived(
    newTitle.trim().length === 0
      ? t('pulls.create_form.title_required')
      : newTitle.length > MAX_TITLE_LEN
        ? t('pulls.create_form.title_too_long', { max: MAX_TITLE_LEN })
        : ''
  );
  let bodyError = $derived(newBody.length > MAX_BODY_LEN ? t('pulls.create_form.body_too_long', { max: MAX_BODY_LEN }) : '');
  let headError = $derived(
    !newHead ? t('pulls.create_form.head_required')
      : newHead === newBase ? t('pulls.create_form.same_branch') : ''
  );
  let canSubmit = $derived(!!newBase && titleError === '' && bodyError === '' && headError === '');

  // Errors appear once a field was edited/left or a submit was attempted —
  // never on a pristine form.
  let attempted = $state(false);
  let touched = $state({ title: false, body: false });
  let showTitleError = $derived(titleError !== '' && (attempted || touched.title));
  let showBodyError = $derived(bodyError !== '' && (attempted || touched.body));
  let showHeadError = $derived(headError !== '' && (attempted || !!newHead));
  let formEl = $state<HTMLFormElement | null>(null);

  $effect(() => {
    loadBranches();
    loadMilestones();
  });

  $effect(() => {
    comparisonScope;
    comparison = null;
    compareError = '';
    comparing = false;
    return comparisonLatest.invalidate;
  });

  async function compareBranches() {
    if (!newBase || headError || comparing) return;
    const current = comparisonLatest.begin();
    comparison = null;
    compareError = '';
    comparing = true;
    try {
      const result = await pulls.compare(owner, repo, newBase, newHead, current.signal);
      if (current()) comparison = result;
    } catch (err) {
      if (current()) compareError = toErrorMessage(err);
    } finally {
      if (current()) comparing = false;
    }
  }

  async function loadBranches() {
    try {
      branches = await repos.branches(owner, repo);
    } catch {
      /* branches unavailable — leave selector empty */
    }
  }

  async function loadMilestones() {
    try {
      milestoneOptions = await milestones.list(owner, repo);
    } catch {
      /* milestones unavailable — milestone selector stays hidden */
    }
  }

  async function preloadTemplate() {
    if (templateLoaded) return;
    try {
      const template = await pulls.template(owner, repo);
      if (template?.content && !newBody) {
        newBody = template.content;
        baselineBody = template.content;
      }
    } catch {
      /* template unavailable — fall back to empty body */
    } finally {
      templateLoaded = true;
    }
  }

  function onMilestonePick(event: Event) {
    const value = (event.currentTarget as HTMLSelectElement).value;
    newMilestone = value === '' ? '' : Number(value);
  }

  async function handleCreate(e: Event) {
    e.preventDefault();
    if (submitting) return;
    if (!canSubmit) {
      attempted = true;
      await tick();
      formEl?.querySelector<HTMLElement>('[aria-invalid="true"]')?.focus();
      return;
    }
    try {
      submitting = true;
      error = '';
      await guard.suspend(async () => {
        const pull = await pulls.create(owner, repo, {
          title: newTitle,
          body: newBody || undefined,
          head_branch: newHead,
          base_branch: newBase,
          draft: newDraft,
          ...(newMilestone === '' ? {} : { milestone_id: newMilestone }),
        });
        await onCreated(pull.number);
      });
    } catch (err) {
      error = toErrorMessage(err, t('errors.create_failed', 'Create failed'));
    } finally {
      submitting = false;
    }
  }
</script>

<div class="create-form gh-card">
  <h2>{t('pulls.create_form.title')}</h2>

  {#if error}
    <ErrorBanner message={error} />
  {/if}

  <form onsubmit={handleCreate} bind:this={formEl} novalidate>
    <div class="branch-row">
      <label>
        {t('pulls.create_form.from')}
        <select
          value={newHead}
          onchange={(event) => { newHead = event.currentTarget.value; }}
          required
          aria-invalid={showHeadError ? 'true' : undefined}
          aria-describedby={showHeadError ? 'pr-head-error' : undefined}
        >
          <option value="" disabled>{t('pulls.create_form.select_branch')}</option>
          {#each branches as b (b.name)}
            <option value={b.name}>{b.name}</option>
          {/each}
        </select>
        {#if showHeadError}<span class="field-error" id="pr-head-error" role="alert">{headError}</span>{/if}
      </label>
      <span class="arrow">→</span>
      <label>
        {t('pulls.create_form.into')}
        <select value={newBase} onchange={(event) => { baseChoice = event.currentTarget.value; }} required>
          {#each branches as b (b.name)}
            <option value={b.name}>{b.name} {b.is_default || b.name === defaultBranch ? t('repo.browser.default_branch') : ''}</option>
          {/each}
        </select>
      </label>
    </div>
    <div>
      <button type="button" class="btn-secondary" disabled={!newBase || !!headError || comparing} onclick={compareBranches}>
        {comparing ? t('common.loading') : t('pulls.compare.action')}
      </button>
    </div>
    {#if compareError}
      <ErrorBanner message={compareError} />
    {/if}
    {#if comparison}
      <section class="comparison" aria-label={t('pulls.compare.action')}>
        {#if comparison.existing_open_pull_requests.length}
          <div role="status">
            {t('pulls.compare.existing')}
            {#each comparison.existing_open_pull_requests as number (number)}
              <a href={`/${owner}/${repo}/pulls/${number}`}>#{number}</a>
            {/each}
          </div>
        {/if}
        {#if comparison.commits.length}
          <h3>{t('pulls.compare.commits', { count: comparison.commits.length })}</h3>
          {#if comparison.commits_truncated}<p class="optional">{t('pulls.compare.truncated')}</p>{/if}
          <ul>
            {#each comparison.commits as commit (commit.sha)}
              <li><a href={buildCommitHref(owner, repo, newHead, commit.sha)}><code>{commit.sha.slice(0, 7)}</code></a> {commit.title}</li>
            {/each}
          </ul>
        {:else}
          <p role="status">{t('pulls.compare.no_commits')}</p>
        {/if}
        <PrDiffView {owner} {repo} diffData={comparison.diff} />
      </section>
    {/if}
    <label>
      {t('pulls.create_form.title_label')}
      <input
        type="text"
        bind:value={newTitle}
        required
        maxlength={MAX_TITLE_LEN}
        placeholder={t('pulls.create_form.title_placeholder')}
        oninput={() => (touched.title = true)}
        onblur={() => (touched.title = true)}
        aria-invalid={showTitleError ? 'true' : undefined}
        aria-describedby={showTitleError ? 'pr-title-error' : undefined}
      />
      {#if showTitleError}<span class="field-error" id="pr-title-error" role="alert">{titleError}</span>{/if}
    </label>
    <label>
      {t('pulls.create_form.description')} <span class="optional">{t('pulls.create_form.description_hint')}</span>
      <textarea
        bind:value={newBody}
        rows="4"
        maxlength={MAX_BODY_LEN}
        placeholder={t('pulls.create_form.description_placeholder')}
        oninput={() => (touched.body = true)}
        onblur={() => (touched.body = true)}
        aria-invalid={showBodyError ? 'true' : undefined}
        aria-describedby={showBodyError ? 'pr-body-error' : undefined}
      ></textarea>
      {#if showBodyError}<span class="field-error" id="pr-body-error" role="alert">{bodyError}</span>{/if}
    </label>
    {#if milestoneOptions.length > 0}
      <label>
        {t('pulls.create_form.milestone')} <span class="optional">({t('issues.create_form_milestone_hint')})</span>
        <select onchange={onMilestonePick}>
          <option value="">{t('issues.create_form_milestone_none')}</option>
          {#each milestoneOptions as ms (ms.id)}
            <option value={ms.id} selected={newMilestone === ms.id}>{ms.title}</option>
          {/each}
        </select>
      </label>
    {/if}
    <label class="draft-option">
      <input type="checkbox" bind:checked={newDraft} />
      <span>{t('pulls.create_form.draft')}</span>
    </label>
    <div class="form-actions">
      <button type="submit" class="btn-primary" disabled={submitting}>
        {submitting ? t('common.loading') : t('pulls.create_form.submit')}
      </button>
      <button type="button" class="btn-secondary" onclick={onCancel}>{t('pulls.create_form.cancel')}</button>
    </div>
  </form>
</div>

<style>
  h2 {
    margin-bottom: 16px;
  }

  form {
    display: flex;
    flex-direction: column;
    gap: 14px;
  }

  label {
    display: flex;
    flex-direction: column;
    gap: 6px;
    font-size: 13px;
    font-weight: 600;
  }

  .optional {
    font-weight: 400;
    color: var(--text-muted);
  }

  .draft-option {
    flex-direction: row;
    align-items: center;
    font-weight: 500;
  }

  .draft-option input {
    width: auto;
  }

  textarea {
    resize: vertical;
  }

  .branch-row {
    display: flex;
    flex-wrap: wrap;
    align-items: flex-end;
    gap: 12px;
  }

  .comparison {
    padding: 12px;
    border: 1px solid var(--border);
    border-radius: 6px;
    overflow-wrap: anywhere;
  }

  .comparison ul {
    padding-inline-start: 22px;
    max-height: 16rem;
    overflow: auto;
  }

  .arrow {
    font-size: 20px;
    color: var(--text-muted);
    margin-bottom: 8px;
  }

</style>
