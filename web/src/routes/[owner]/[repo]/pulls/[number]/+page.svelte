<script lang="ts">
  // PR detail page — orchestrator. Loads PR state and delegates the heavy
  // UI to focused components under $lib/components/pulls/:
  //   PrReviewersBox / PrMergeBox / PrTimeline / PrThreads / PrDiffView / PrReviewForm
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import LoadingState from '$lib/components/LoadingState.svelte';
  import { page } from '$app/state';
  import AttachmentPanel from '$lib/components/AttachmentPanel.svelte';
  import PrReviewersBox from '$lib/components/pulls/PrReviewersBox.svelte';
  import PrMilestoneBox from '$lib/components/pulls/PrMilestoneBox.svelte';
  import PrMergeBox from '$lib/components/pulls/PrMergeBox.svelte';
  import PrTimeline from '$lib/components/pulls/PrTimeline.svelte';
  import PrThreads from '$lib/components/pulls/PrThreads.svelte';
  import PrDiffView from '$lib/components/pulls/PrDiffView.svelte';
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
  import type { PrTimelineEvent, PrReview, PullRequest, ReviewComment } from '$lib/types/entities';

  const t = createT();
  const latest = createLatest();

  let owner = $derived(page.params.owner!);
  let repo = $derived(page.params.repo!);
  let number = $derived(parseInt(page.params.number!));
  let pr = $state<PullRequest | null>(null);
  let diffData = $state<PrDiff | null>(null);
  let reviewList = $state<PrReview[]>([]);
  let reviewComments = $state<ReviewComment[]>([]);
  let timeline = $state<PrTimelineEvent[]>([]);
  let mergeQueue = $state<MergeQueueEntry[]>([]);
  let loading = $state(true);
  let error = $state('');
  let activeTab = $state('conversation');
  let updatingDraft = $state(false);

  $effect(() => {
    void loadPR();
  });

  async function loadPR() {
    const reqOwner = owner;
    const reqRepo = repo;
    const reqNumber = number;
    const isCurrent = latest.begin();
    try {
      loading = true;
      error = '';
      const [prData, diffResult, reviewResult, commentsResult, timelineResult, queueResult] = await Promise.all([
        pulls.get(reqOwner, reqRepo, reqNumber),
        pulls.diff(reqOwner, reqRepo, reqNumber).catch(() => null),
        reviews.list(reqOwner, reqRepo, reqNumber).catch(() => []),
        reviews.comments(reqOwner, reqRepo, reqNumber).catch(() => []),
        reviews.timeline(reqOwner, reqRepo, reqNumber).catch(() => []),
        pulls.mergeQueue(reqOwner, reqRepo).catch(() => []),
      ]);
      if (!isCurrent()) return;
      pr = prData;
      diffData = diffResult;
      reviewList = reviewResult || [];
      reviewComments = commentsResult || [];
      timeline = timelineResult || [];
      mergeQueue = queueResult || [];
    } catch (e: unknown) {
      if (!isCurrent()) return;
      error = toErrorMessage(e);
    } finally {
      if (isCurrent()) {
        loading = false;
      }
    }
  }

  async function toggleDraft() {
    if (!pr) return;
    try {
      updatingDraft = true;
      pr = await pulls.update(owner, repo, number, { draft: !pr.is_draft });
    } catch (e: unknown) {
      toast.error(toErrorMessage(e));
    } finally {
      updatingDraft = false;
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

    <AttachmentPanel {owner} {repo} target="pulls" targetId={number} />

    <!-- Tabs -->
    <div class="pr-tabs">
      <button class="tab" class:active={activeTab === 'conversation'} onclick={() => activeTab = 'conversation'}>
        {t('pulls.tabs.conversation')}
      </button>
      <button class="tab" class:active={activeTab === 'diff'} onclick={() => activeTab = 'diff'}>
        {t('pulls.tabs.changes')}
      </button>
      <button class="tab" class:active={activeTab === 'review'} onclick={() => activeTab = 'review'}>
        {t('pulls.tabs.reviews')} ({reviewList.length})
      </button>
    </div>

    <!-- Conversation tab -->
    {#if activeTab === 'conversation'}
      <div class="conversation">
        <PrReviewersBox {owner} {repo} prNumber={number} />

        <PrMilestoneBox {owner} {repo} {pr} onChanged={loadPR} />

        {#if pr.head_sha}
          <PrChecks {owner} {repo} {number} headSha={pr.head_sha} />
        {/if}

        {#if pr.state === 'open'}
          <PrMergeBox {owner} {repo} prNumber={number} {pr} {mergeQueue} onChanged={loadPR} />
        {/if}

        {#if timeline.length > 0}
          <PrTimeline events={timeline} />
        {/if}

        <PrThreads {owner} {repo} prNumber={number} {pr} comments={reviewComments} onChanged={loadPR} />
      </div>
    {/if}

    <!-- Diff tab -->
    {#if activeTab === 'diff'}
      <PrDiffView {owner} {repo} prNumber={number} {pr} {diffData} comments={reviewComments} onChanged={loadPR} />
    {/if}

    <!-- Review tab -->
    {#if activeTab === 'review'}
      <PrReviewForm {owner} {repo} prNumber={number} onSubmitted={loadPR} />
      <PrReviewList {owner} {repo} prNumber={number} reviews={reviewList} onDismissed={loadPR} />
    {/if}
  </div>
{/if}

<style>
  .pr-detail { max-width: 1200px; }

  .pr-tabs {
    display: flex;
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
  }
  .tab.active {
    color: var(--text-primary);
    font-weight: 600;
    border-bottom-color: var(--orange);
  }

</style>
