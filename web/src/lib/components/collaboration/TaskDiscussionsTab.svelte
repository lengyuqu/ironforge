<script lang="ts">
  import type { CollabDecision, CollabQuestion, CollabSession } from '$lib/api/collaboration';
  import Button from '$lib/components/Button.svelte';
  import DecisionPanel from '$lib/components/collaboration/DecisionPanel.svelte';
  import NewQuestionForm from '$lib/components/collaboration/NewQuestionForm.svelte';
  import QuestionCard from '$lib/components/collaboration/QuestionCard.svelte';
  import SectionCard from '$lib/components/collaboration/SectionCard.svelte';
  import StatusBadge from '$lib/components/collaboration/StatusBadge.svelte';
  import { createT } from '$lib/i18n';
  import { KNOWN, formatTime, shortId } from '$lib/utils/collaboration';

  interface Props {
    owner: string;
    repo: string;
    taskId: string;
    taskVersion: number;
    userId: number | null;
    sessions: Map<string, CollabSession> | null;
    questions: CollabQuestion[];
    questionsCursor: string | null;
    questionsLoading: boolean;
    questionsError: string;
    decisions: CollabDecision[];
    decisionsCursor: string | null;
    decisionsLoading: boolean;
    decisionsError: string;
    onQuestionChanged: () => void;
    onLoadMoreQuestions: () => void;
    onDecisionsChanged: () => void;
    onLoadMoreDecisions: () => void;
  }

  let {
    owner,
    repo,
    taskId,
    taskVersion,
    userId,
    sessions,
    questions,
    questionsCursor,
    questionsLoading,
    questionsError,
    decisions,
    decisionsCursor,
    decisionsLoading,
    decisionsError,
    onQuestionChanged,
    onLoadMoreQuestions,
    onDecisionsChanged,
    onLoadMoreDecisions,
  }: Props = $props();

  const t = createT();
  let openQuestionId = $state<string | null>(null);
</script>

<SectionCard
  title={t('collab.questions.title')}
  note={t('collab.questions.note')}
  loading={questionsLoading && questions.length === 0}
  error={questionsError}
  count={questions.length}
>
  {#if questions.length === 0}
    <p class="muted">{t('collab.none')}</p>
  {:else}
    <ul class="list">
      {#each questions as q (q.id)}
        <li>
          <div class="row">
            <span class="grow text">{q.title}</span>
            <StatusBadge
              value={q.status}
              prefix="collab.question_status"
              known={KNOWN.questionStatus}
              good={['answered']}
              warn={['open']}
            />
            <Button size="sm" onclick={() => (openQuestionId = openQuestionId === q.id ? null : q.id)}>
              {openQuestionId === q.id ? t('collab.hide') : t('collab.show')}
            </Button>
          </div>
          {#if openQuestionId === q.id}
            <QuestionCard {owner} {repo} questionId={q.id} {userId} onChanged={onQuestionChanged} />
          {/if}
        </li>
      {/each}
    </ul>
  {/if}
  {#if questionsCursor}
    <Button size="sm" disabled={questionsLoading} onclick={onLoadMoreQuestions}>{t('collab.load_more')}</Button>
  {/if}
</SectionCard>

<SectionCard title={t('collab_decisions.question.ask')}>
  <NewQuestionForm
    {owner}
    {repo}
    {taskId}
    {taskVersion}
    sessions={sessions ? [...sessions.values()] : []}
    onCreated={onQuestionChanged}
  />
</SectionCard>

<SectionCard
  title={t('collab.decisions.title')}
  note={t('collab.decisions.note')}
  loading={decisionsLoading && decisions.length === 0}
  error={decisionsError}
  count={decisions.length}
>
  {#if decisions.length === 0}
    <p class="muted">{t('collab.none')}</p>
  {:else}
    <ul class="list">
      {#each decisions as d (d.id)}
        <li>
          <div class="row">
            <span class="muted">#{d.sequence}</span>
            <strong class="grow text">{d.title}</strong>
            <StatusBadge value={d.status} prefix="collab.decision_status" known={KNOWN.decisionStatus} good={['active']} bad={['revoked']} warn={['superseded']} />
            <StatusBadge value={d.context_freshness} prefix="collab.freshness" known={KNOWN.freshness} good={['fresh']} warn={['stale']} />
          </div>
          <div class="body">{d.rationale}</div>
          <p class="muted">
            {t('collab.decisions.by', { kind: d.actor_kind, id: shortId(d.actor_id) })} · {formatTime(d.created_at)}
          </p>
          {#if d.change}
            <p class="muted text">{d.change.kind}: {d.change.reason}</p>
          {/if}
        </li>
      {/each}
    </ul>
  {/if}
  {#if decisionsCursor}
    <Button size="sm" disabled={decisionsLoading} onclick={onLoadMoreDecisions}>{t('collab.load_more')}</Button>
  {/if}
</SectionCard>

<SectionCard title={t('collab_decisions.panel.title')}>
  <DecisionPanel {owner} {repo} {taskId} {taskVersion} {decisions} {questions} onChanged={onDecisionsChanged} />
</SectionCard>

<style>
  .muted { color: var(--text-muted); font-size: 12px; margin: 2px 0; }
  .text { overflow-wrap: anywhere; min-width: 0; }
  .grow { flex: 1 1 200px; min-width: 0; }
  .row { display: flex; align-items: center; gap: 8px; flex-wrap: wrap; }
  .list { list-style: none; margin: 0 0 8px; padding: 0; }
  .list > li { padding: 8px 0; border-top: 1px solid var(--border-light); }
  .list > li:first-child { border-top: none; }
  .body { white-space: pre-wrap; overflow-wrap: anywhere; margin: 6px 0; font-size: 14px; }
</style>
