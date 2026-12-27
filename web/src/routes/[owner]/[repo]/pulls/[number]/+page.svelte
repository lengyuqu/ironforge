<script lang="ts">
  // PR detail page — orchestrator. Loads PR state and delegates the heavy
  // UI to focused components under $lib/components/pulls/:
  //   PrReviewersBox / PrMergePanel / PrTimeline / PrThreads / PrDiffView / PrReviewForm
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import LoadingState from '$lib/components/LoadingState.svelte';
  import { page } from '$app/state';
  import AttachmentPanel from '$lib/components/AttachmentPanel.svelte';
  import PrReviewersBox from '$lib/components/pulls/PrReviewersBox.svelte';
  import PrMilestoneBox from '$lib/components/pulls/PrMilestoneBox.svelte';
  import PrMergePanel from '$lib/components/pulls/PrMergePanel.svelte';
  import PrAiContext from '$lib/components/pulls/PrAiContext.svelte';
  import PrTimeline from '$lib/components/pulls/PrTimeline.svelte';
  import PrThreads from '$lib/components/pulls/PrThreads.svelte';
  import PrDiffView from '$lib/components/pulls/PrDiffView.svelte';
  import PrCommitList from '$lib/components/pulls/PrCommitList.svelte';
  import PrReviewForm from '$lib/components/pulls/PrReviewForm.svelte';
  import { pulls, reviews } from '$lib/api/client.svelte';
  import PrReviewList from '$lib/components/pulls/PrReviewList.svelte';
  import PrHeader from '$lib/components/pulls/PrHeader.svelte';
  import PrChecks from '$lib/components/pulls/PrChecks.svelte';
  import type { MergeQueueEntry, PrDiff } from '$lib/api/pulls';
  import { createT } from '$lib/i18n';
  import { createLatest } from '$lib/utils/latest';
  import { toast } from '$lib/components/toast.svelte';
  import { toErrorMessage } from '$lib/utils/error';
  import { buildQueryHref, readEnumParam } from '$lib/utils/urlQuery';
  import type { PrTimelineEvent, PrReview, PullRequest, ReviewComment } from '$lib/types/entities';

  const t = createT();
  const latest = createLatest();
  const diffLatest = createLatest();
  const tabs = ['conversation', 'commits', 'changes', 'reviews'] as const;

  let owner = $derived(page.params.owner!);
  let repo = $derived(page.params.repo!);
  let number = $derived(parseInt(page.params.number!));
  let pr = $state<PullRequest | null>(null);
  let diffData = $state<PrDiff | null>(null);
  let diffLoading = $state(true);
  let diffError = $state('');
  let reviewList = $state<PrReview[]>([]);
  let reviewComments = $state<ReviewComment[]>([]);
  let timeline = $state<PrTimelineEvent[]>([]);
  let mergeQueue = $state<MergeQueueEntry[]>([]);
  let loading = $state(true);
  let error = $state('');
  const activeTab = $derived(readEnumParam(page.url, 'tab', 'conversation', tabs));
  let updatingDraft = $state(false);
  const exportKey = $derived(`${owner}/${repo}/${number}`);
  let exportsInFlight = $state<string[]>([]);

  $effect(() => {
    void loadPR();
    return latest.invalidate;
  });

  $effect(() => {
    if (activeTab === 'changes' && !loading && pr) {
      void loadDiff(owner, repo, number);
      return diffLatest.invalidate;
    }
  });

  async function loadPR() {
    const reqOwner = owner;
    const reqRepo = repo;
    const reqNumber = number;
    const isCurrent = latest.begin();
    try {
      loading = true;
      error = '';
      const [prData, reviewResult, commentsResult, timelineResult, queueResult] = await Promise.all([
        pulls.get(reqOwner, reqRepo, reqNumber),
        reviews.list(reqOwner, reqRepo, reqNumber).catch(() => []),
        reviews.comments(reqOwner, reqRepo, reqNumber).catch(() => []),
        reviews.timeline(reqOwner, reqRepo, reqNumber).catch(() => []),
        pulls.mergeQueue(reqOwner, reqRepo).catch(() => []),
      ]);
      if (!isCurrent()) return;
      pr = prData;
      reviewList = reviewResult || [];
      reviewComments = commentsResult || [];
      timeline = timelineResult || [];
      mergeQueue = queueResult || [];
    } catch (e: unknown) {
      if (!isCurrent()) return;
      pr = null;
      error = toErrorMessage(e);
    } finally {
      if (isCurrent()) {
        loading = false;
      }
    }
  }

  async function loadDiff(owner: string, repo: string, number: number) {
    const current = diffLatest.begin();
    diffLoading = true;
    diffError = '';
    try {
      const result = await pulls.diff(owner, repo, number, current.signal);
      if (current()) diffData = result;
    } catch (e) {
      if (current()) diffError = toErrorMessage(e, t('errors.load_failed'));
    } finally {
      if (current()) diffLoading = false;
    }
  }

  function tabHref(tab: typeof tabs[number]) {
    return buildQueryHref(page.url, { tab: tab === 'conversation' ? null : tab, commit_page: null, commit_snapshot: null });
  }

  async function toggleDraft() {
    if (!pr) return;
    try {
      updatingDraft = true;
      // The update returns a bare row. Reload the enriched PR and its current gates.
      await pulls.update(owner, repo, number, { draft: !pr.is_draft });
      await loadPR();
    } catch (e: unknown) {
      toast.error(toErrorMessage(e));
    } finally {
      updatingDraft = false;
    }
  }

  async function downloadExport() {
    const key = exportKey;
    if (exportsInFlight.includes(key)) return;
    exportsInFlight = [...exportsInFlight, key];
    try {
      await pulls.downloadExport(owner, repo, number);
    } catch (e) {
      if (key === exportKey) toast.error(toErrorMessage(e, t('errors.load_failed')));
    } finally {
      exportsInFlight = exportsInFlight.filter((entry) => entry !== key);
    }
  }
</script>

<svelte:head>
  <title>{t('pulls.page_title_number', { number })} · {owner}/{repo} · IronForge</title>
</svelte:head>

{#if error}
  <ErrorBanner message={error} />
{/if}

{#if loading}
  <LoadingState />
{:else if pr}
  <div class="pr-detail">
    <PrHeader {pr} {updatingDraft} onToggleDraft={toggleDraft} />

    <button type="button" class="btn-outline btn-sm export-button" disabled={exportsInFlight.includes(exportKey)} onclick={downloadExport}>
      {exportsInFlight.includes(exportKey) ? t('common.loading') : t('pulls.download_json')}
    </button>

    <AttachmentPanel {owner} {repo} target="pulls" targetId={number} />

    <nav class="pr-tabs" aria-label={t('pulls.tabs.sections')}>
      {#each tabs as tab (tab)}
        <a class="tab" class:active={activeTab === tab} href={tabHref(tab)} aria-current={activeTab === tab ? 'page' : undefined}>
          {t(`pulls.tabs.${tab}`)}{tab === 'reviews' ? ` (${reviewList.length})` : ''}
        </a>
      {/each}
    </nav>

    <!-- Conversation tab -->
    {#if activeTab === 'conversation'}
      <div class="conversation">
        <PrReviewersBox {owner} {repo} prNumber={number} />

        <PrMilestoneBox {owner} {repo} {pr} onChanged={loadPR} />

        {#if pr.head_sha}
          <PrChecks {owner} {repo} {number} headSha={pr.head_sha} />
        {/if}

        {#if pr.state === 'open'}
          {#key exportKey}
            <PrMergePanel {owner} {repo} prNumber={number} {pr} {mergeQueue} onChanged={loadPR} />
          {/key}
        {/if}

        {#if timeline.length > 0}
          <PrTimeline events={timeline} />
        {/if}

        <PrAiContext {owner} {repo} prNumber={number} />

        <PrThreads {owner} {repo} prNumber={number} {pr} comments={reviewComments} onChanged={loadPR} />
      </div>
    {/if}

    {#if activeTab === 'commits'}
      <PrCommitList {owner} {repo} {number} />
    {/if}

    {#if activeTab === 'changes'}
      {#if diffLoading}
        <LoadingState />
      {:else if diffError}
        <ErrorBanner message={diffError}>
          <button class="btn-outline btn-sm" type="button" onclick={() => loadDiff(owner, repo, number)}>{t('common.retry')}</button>
        </ErrorBanner>
      {:else}
        <PrDiffView {owner} {repo} prNumber={number} {pr} {diffData} comments={reviewComments} onChanged={loadPR} />
      {/if}
    {/if}

    <!-- Review tab -->
    {#if activeTab === 'reviews'}
      <PrReviewForm {owner} {repo} prNumber={number} onSubmitted={loadPR} />
      <PrReviewList {owner} {repo} prNumber={number} reviews={reviewList} onDismissed={loadPR} />
    {/if}
  </div>
{/if}

<style>
  .pr-detail { max-width: 1200px; }
  .export-button { margin-bottom: 12px; }

  .pr-tabs {
    display: flex;
    flex-wrap: wrap;
    gap: 0;
    border-bottom: 1px solid var(--border);
    margin-bottom: 16px;
  }

  .tab {
    padding: 8px 16px;
    background: none;
    border: none;
    border-bottom: 2px solid transparent;
    color: var(--text-secondary);
    font-size: 14px;
    cursor: pointer;
    text-decoration: none;
  }
  .tab.active {
    color: var(--text-primary);
    font-weight: 600;
    border-bottom-color: var(--orange);
  }

</style>
