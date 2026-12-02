<script lang="ts">
  import { goto } from '$app/navigation';
  import { page } from '$app/state';
  import { issues } from '$lib/api/client.svelte';
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import LoadingState from '$lib/components/LoadingState.svelte';
  import IssueSelector from '$lib/components/issues/IssueSelector.svelte';
  import IssueTimePanel from '$lib/components/issues/IssueTimePanel.svelte';
  import { createT } from '$lib/i18n';
  import type { Issue } from '$lib/types/entities';
  import { toErrorMessage } from '$lib/utils/error';
  import { createLatest } from '$lib/utils/latest';
  import { buildQueryHref, readPositiveIntParam } from '$lib/utils/urlQuery';

  const t = createT();
  const issuesLatest = createLatest();
  const selectionLatest = createLatest();
  const owner = $derived(page.params.owner!);
  const repo = $derived(page.params.repo!);
  const number = $derived(readPositiveIntParam(page.url, 'issue'));
  let issueList = $state<Issue[]>([]);
  let selectedIssue = $state<Issue | null>(null);
  let issuesLoading = $state(true);
  let selectionLoading = $state(false);
  let listError = $state('');
  let selectionError = $state('');

  $effect(() => {
    void loadIssues(owner, repo);
    return issuesLatest.invalidate;
  });

  $effect(() => {
    void loadSelection(owner, repo, number);
    return selectionLatest.invalidate;
  });

  async function loadIssues(owner: string, repo: string) {
    const current = issuesLatest.begin();
    issuesLoading = true;
    listError = '';
    issueList = [];
    try {
      const result = await issues.list(owner, repo, 'open', 1, 100);
      if (current()) issueList = result.data;
    } catch (e) {
      if (current()) listError = toErrorMessage(e, t('errors.load_failed'));
    } finally {
      if (current()) issuesLoading = false;
    }
  }

  async function loadSelection(owner: string, repo: string, number: number | null) {
    const current = selectionLatest.begin();
    selectedIssue = null;
    selectionError = '';
    selectionLoading = number !== null;
    if (number === null) return;
    try {
      const result = await issues.get(owner, repo, number);
      if (current()) selectedIssue = result;
    } catch (e) {
      if (current()) selectionError = toErrorMessage(e, t('errors.load_failed'));
    } finally {
      if (current()) selectionLoading = false;
    }
  }

  function selectIssue(issue: number) {
    if (issue === number) return;
    void goto(buildQueryHref(page.url, { issue, page: null }), { keepFocus: true });
  }

  function openIssue(event: SubmitEvent & { currentTarget: HTMLFormElement }) {
    event.preventDefault();
    const value = Number(new FormData(event.currentTarget).get('number'));
    if (Number.isSafeInteger(value) && value > 0) selectIssue(value);
  }
</script>

<svelte:head>
  <title>{t('time_tracking.title')} · {owner}/{repo} · IronForge</title>
</svelte:head>

<div class="page-header">
  <h1>{t('time_tracking.title')}</h1>
</div>

<div class="layout">
  <div>
    <form class="issue-lookup" onsubmit={openIssue}>
      <label for="time-issue-number">{t('time_tracking.issue_number')}</label>
      <div>
        <input id="time-issue-number" name="number" type="number" required min="1" step="1" value={number ?? ''} />
        <button class="btn-outline" type="submit">{t('time_tracking.open_issue')}</button>
      </div>
    </form>

    {#if listError}<ErrorBanner message={listError} />{/if}
    <IssueSelector issues={issueList} loading={issuesLoading} selectedId={selectedIssue?.id ?? null}
      onSelect={(issue) => selectIssue(issue.number)} />
  </div>

  <div class="main-panel">
    {#if selectionLoading}
      <LoadingState />
    {:else if selectionError}
      <ErrorBanner message={selectionError}>
        <button type="button" class="btn-outline btn-sm" onclick={() => loadSelection(owner, repo, number)}>{t('common.retry')}</button>
      </ErrorBanner>
    {:else if selectedIssue}
      <a class="issue-link" href={`/${owner}/${repo}/issues/${selectedIssue.number}`}>#{selectedIssue.number} {selectedIssue.title}</a>
      {#key `${owner}/${repo}/${selectedIssue.number}`}
        <IssueTimePanel {owner} {repo} issueNumber={selectedIssue.number} pageParam="page" />
      {/key}
    {:else}
      <p class="select-hint surface">{t('time_tracking.select_hint')}</p>
    {/if}
  </div>
</div>

<style>
  h1 { margin: 0; }
  .layout { display: grid; grid-template-columns: 240px minmax(0, 1fr); gap: 20px; align-items: start; }
  .issue-lookup { margin-bottom: 16px; }
  .issue-lookup > div { display: flex; gap: 8px; margin-top: 6px; }
  .issue-lookup input { width: 100%; min-width: 0; }
  .main-panel { min-width: 0; }
  .select-hint { margin: 0; padding: 48px 24px; text-align: center; color: var(--text-secondary); }
  .issue-link { font-size: 1.2rem; font-weight: 600; overflow-wrap: anywhere; }
  @media (max-width: 600px) { .layout { grid-template-columns: minmax(0, 1fr); } }
</style>
