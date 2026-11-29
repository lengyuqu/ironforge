<script lang="ts">
  import type { CollabSession, CollabTask, CompletionStatus } from '$lib/api/collaboration';
  import ConditionsCard from '$lib/components/collaboration/ConditionsCard.svelte';
  import ReassignForm from '$lib/components/collaboration/ReassignForm.svelte';
  import SectionCard from '$lib/components/collaboration/SectionCard.svelte';
  import StatusBadge from '$lib/components/collaboration/StatusBadge.svelte';
  import { createT } from '$lib/i18n';
  import { KNOWN, formatTime, shortId } from '$lib/utils/collaboration';

  interface Props {
    owner: string;
    repo: string;
    taskId: string;
    task: CollabTask;
    sessions: Map<string, CollabSession> | null;
    sessionLabel: (id: string | null) => string;
    completion: CompletionStatus | null;
    completionError: string;
    onCompletionChanged: () => void;
    onTaskChanged: () => void;
  }

  let {
    owner,
    repo,
    taskId,
    task,
    sessions,
    sessionLabel,
    completion,
    completionError,
    onCompletionChanged,
    onTaskChanged,
  }: Props = $props();

  const t = createT();
</script>

<SectionCard title={t('collab.task.details')} note={t('collab.task.details_note')}>
  <dl class="facts">
    <dt>{t('collab.field.owner_session')}</dt>
    <dd>
      <span class="text">{sessionLabel(task.owner_session_id)}</span>
      {#if task.owner_session_id}
        {#if sessions?.get(task.owner_session_id)}
          <StatusBadge
            value={sessions.get(task.owner_session_id)!.state}
            prefix="collab.session_state"
            known={KNOWN.sessionState}
            good={['online']}
          />
          <span class="muted">{t('collab.self_reported')}</span>
        {:else}
          <span class="muted">{t('collab.session_state_unknown')}</span>
        {/if}
      {/if}
    </dd>
    <dt>{t('collab.field.branch')}</dt>
    <dd class="mono text">{task.branch ?? '—'}</dd>
    <dt>{t('collab.field.paths')}</dt>
    <dd>
      {#if task.paths.length === 0}
        —
      {:else}
        <ul class="paths">
          {#each task.paths as p}<li class="mono text">{p}</li>{/each}
        </ul>
      {/if}
      <span class="muted">
        {task.paths_declared_at
          ? t('collab.paths_declared_at', { time: formatTime(task.paths_declared_at) })
          : t('collab.paths_declared_unknown')}
      </span>
    </dd>
    <dt>{t('collab.field.links')}</dt>
    <dd>
      {#if task.issue_number != null}<a href={`/${owner}/${repo}/issues/${task.issue_number}`}>#{task.issue_number}</a>{/if}
      {#if task.pr_number != null}<a href={`/${owner}/${repo}/pulls/${task.pr_number}`}>PR #{task.pr_number}</a>{/if}
      {#if task.issue_number == null && task.pr_number == null}—{/if}
    </dd>
    <dt>{t('collab.field.version')}</dt>
    <dd>{task.version} · {t('collab.field.last_message_seq')} {task.last_message_seq}</dd>
    <dt>{t('collab.field.created')}</dt>
    <dd>{formatTime(task.created_at)}</dd>
    <dt>{t('collab.field.updated')}</dt>
    <dd>{formatTime(task.updated_at)}</dd>
    <dt>ID</dt>
    <dd class="mono">{task.id}</dd>
  </dl>
  {#if task.description}<div class="body">{task.description}</div>{/if}
</SectionCard>

<SectionCard title={t('collab.completion.title')} note={t('collab.completion.note')} error={completionError}>
  {#if completion}
    <p class="row">
      <StatusBadge
        value={completion.overall}
        prefix="collab.overall"
        known={KNOWN.overall}
        good={['all_satisfied']}
        warn={['incomplete']}
        bad={['unsatisfied']}
      />
      {#if completion.declared_done_without_evidence}
        <span class="warn">{t('collab.completion.done_without_evidence')}</span>
      {/if}
    </p>
    <ul class="list">
      {#each completion.conditions as c (c.id)}
        <li>
          <div class="row">
            <strong>{KNOWN.condition.includes(c.id as never) ? t(`collab.condition.${c.id}`) : c.id}</strong>
            <StatusBadge
              value={c.status}
              prefix="collab.condition_status"
              known={KNOWN.conditionStatus}
              good={['satisfied']}
              warn={['stale', 'unknown']}
              bad={['unsatisfied']}
            />
          </div>
          <p class="muted text">{c.detail}</p>
          {#each c.evidence as ev}
            <p class="muted mono">
              {t('collab.completion.pipeline', { id: ev.pipeline_id })} · {ev.status ?? '—'}
              {#if ev.commit_sha}· {shortId(ev.commit_sha)}{/if}
            </p>
          {/each}
        </li>
      {/each}
    </ul>
    {#if completion.observed_branch_head}
      <p class="muted">{t('collab.completion.head')}: <code>{shortId(completion.observed_branch_head)}</code></p>
    {/if}
  {/if}
</SectionCard>

<SectionCard title={t('collab.conditions.title')} note={t('collab.conditions.note')}>
  {#if completion}
    <ConditionsCard {owner} {repo} {taskId} defined={completion.defined} onChanged={onCompletionChanged} />
  {/if}
</SectionCard>

<SectionCard title={t('collab_relations.reassign.title')} note={t('collab_relations.reassign.note')}>
  <ReassignForm {owner} {repo} {task} onChanged={onTaskChanged} />
</SectionCard>

<style>
  .muted { color: var(--text-muted); font-size: 12px; margin: 2px 0; }
  .warn { color: var(--yellow); font-size: 12px; }
  .text { overflow-wrap: anywhere; min-width: 0; }
  .mono { font-family: var(--font-mono); font-size: 12px; }
  .row { display: flex; align-items: center; gap: 8px; flex-wrap: wrap; }
  .list { list-style: none; margin: 0 0 8px; padding: 0; }
  .list > li { padding: 8px 0; border-top: 1px solid var(--border-light); }
  .list > li:first-child { border-top: none; }
  .facts { display: grid; grid-template-columns: max-content 1fr; gap: 6px 16px; margin: 0; font-size: 13px; }
  .facts dt { color: var(--text-secondary); }
  .facts dd { margin: 0; min-width: 0; display: flex; flex-wrap: wrap; align-items: center; gap: 6px; }
  .paths { margin: 2px 0; padding-left: 16px; width: 100%; }
  .body { white-space: pre-wrap; overflow-wrap: anywhere; margin: 6px 0; font-size: 14px; }
  code { font-family: var(--font-mono); font-size: 12px; }
  @media (max-width: 600px) { .facts { grid-template-columns: 1fr; } }
</style>
