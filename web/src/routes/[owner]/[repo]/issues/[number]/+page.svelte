<script lang="ts">
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import LoadingState from '$lib/components/LoadingState.svelte';
  import { page } from '$app/state';
  import AttachmentPanel from '$lib/components/AttachmentPanel.svelte';
  import { issues, type ReactionSummary } from '$lib/api/client.svelte';
  import { createT } from '$lib/i18n';
  import { createLatest } from '$lib/utils/latest';
  import { toErrorMessage } from '$lib/utils/error';
  import type { Issue, IssueComment } from '$lib/types/entities';
  import CommentCard from '$lib/components/issues/CommentCard.svelte';
  import AssigneesPanel from '$lib/components/issues/AssigneesPanel.svelte';
  import IssueMilestonePanel from '$lib/components/issues/IssueMilestonePanel.svelte';
  import IssueTimePanel from '$lib/components/issues/IssueTimePanel.svelte';
  import IssueHeader from '$lib/components/issues/IssueHeader.svelte';
  import IssueLabelsEditor from '$lib/components/issues/IssueLabelsEditor.svelte';
  import IssueCommentForm from '$lib/components/issues/IssueCommentForm.svelte';

  const t = createT();
  const latest = createLatest();

  let owner = $derived(page.params.owner!);
  let repo = $derived(page.params.repo!);
  let number = $derived(Number(page.params.number));

  let issue = $state<Issue | null>(null);
  let commentList = $state<IssueComment[]>([]);
  let loading = $state(true);
  let error = $state('');
  let issueReactions = $state<ReactionSummary[]>([]);
  let commentReactions = $state<Record<number, ReactionSummary[]>>({});

  $effect(() => {
    void loadIssue();
  });

  async function loadIssue() {
    const reqOwner = owner;
    const reqRepo = repo;
    const reqNumber = number;
    const isCurrent = latest.begin();
    try {
      loading = true;
      error = '';
      const [issueData, commentsData, reactionsData] = await Promise.all([
        issues.get(reqOwner, reqRepo, reqNumber),
        issues.comments(reqOwner, reqRepo, reqNumber),
        issues.listReactions(reqOwner, reqRepo, reqNumber).catch(() => [] as ReactionSummary[]),
      ]);
      if (!isCurrent()) return;
      issue = issueData;
      commentList = commentsData || [];
      issueReactions = reactionsData || [];

      const commentIds = (commentsData || []).map((c) => c.id);
      const reactionEntries = await Promise.all(
        commentIds.map(async (id) => {
          const rows = await issues
            .listCommentReactions(reqOwner, reqRepo, id)
            .catch(() => [] as ReactionSummary[]);
          return [id, rows || []] as const;
        }),
      );
      if (!isCurrent()) return;
      commentReactions = Object.fromEntries(reactionEntries);
    } catch (e: unknown) {
      if (!isCurrent()) return;
      error = toErrorMessage(e, t('errors.load_failed', 'Load failed'));
    } finally {
      if (isCurrent()) {
        loading = false;
      }
    }
  }

  async function toggleIssueReaction(content: string) {
    try {
      const mine = issueReactions.find((r) => r.content === content && r.reacted_by_me);
      issueReactions = mine
        ? await issues.removeReaction(owner, repo, number, content)
        : await issues.addReaction(owner, repo, number, content);
    } catch (e: unknown) {
      error = toErrorMessage(e);
    }
  }

  async function toggleCommentReaction(commentId: number, content: string) {
    try {
      const rows = commentReactions[commentId] || [];
      const mine = rows.find((r) => r.content === content && r.reacted_by_me);
      commentReactions[commentId] = mine
        ? await issues.removeCommentReaction(owner, repo, commentId, content)
        : await issues.addCommentReaction(owner, repo, commentId, content);
    } catch (e: unknown) {
      error = toErrorMessage(e);
    }
  }
</script>

<svelte:head>
  <title>{issue?.title || `${t('issues.title')} #${number}`} · {owner}/{repo} · IronForge</title>
</svelte:head>

{#if error}
  <ErrorBanner message={error} />
{/if}

{#if loading}
  <LoadingState />
{:else if issue}
  <div class="issue-detail">
    <IssueHeader {issue} />

    {#key `${owner}/${repo}/${number}`}
      <IssueLabelsEditor {owner} {repo} {number} onSaved={(labels) => { if (issue) issue.labels = labels; }} />
    {/key}

    <AssigneesPanel {owner} {repo} issueNumber={number} />

    <IssueMilestonePanel
      {owner}
      {repo}
      issueNumber={number}
      milestoneId={issue.milestone_id}
      onChanged={loadIssue}
    />

    {#if issue.body}
      <CommentCard
        author={issue.author}
        createdAt={issue.created_at}
        body={issue.body}
        reactions={issueReactions}
        onToggleReaction={toggleIssueReaction}
      />
    {/if}

    <AttachmentPanel {owner} {repo} target="issues" targetId={number} />

    {#key `${owner}/${repo}/${number}`}
      <IssueTimePanel {owner} {repo} issueNumber={number} />
    {/key}

    {#each commentList as comment (comment.id)}
      <CommentCard
        author={comment.author}
        createdAt={comment.created_at}
        body={comment.body}
        reactions={commentReactions[comment.id] || []}
        onToggleReaction={(content) => toggleCommentReaction(comment.id, content)}
      >
        {#snippet children()}
          <AttachmentPanel {owner} {repo} target="issues/comments" targetId={comment.id} />
        {/snippet}
      </CommentCard>
    {/each}

    <IssueCommentForm
      {owner}
      {repo}
      issueNumber={number}
      issueState={issue.state}
      onError={(message) => (error = message)}
      onChanged={loadIssue}
    />
  </div>
{/if}

<style>
  .issue-detail { max-width: 800px; }

</style>
