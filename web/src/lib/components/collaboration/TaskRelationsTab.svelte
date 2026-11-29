<script lang="ts">
  import type { DependencyList, OverlapItem } from '$lib/api/collaboration';
  import Button from '$lib/components/Button.svelte';
  import DependenciesEditor from '$lib/components/collaboration/DependenciesEditor.svelte';
  import SectionCard from '$lib/components/collaboration/SectionCard.svelte';
  import StatusBadge from '$lib/components/collaboration/StatusBadge.svelte';
  import TakeoversCard from '$lib/components/collaboration/TakeoversCard.svelte';
  import WorkPackagesCard from '$lib/components/collaboration/WorkPackagesCard.svelte';
  import { createT } from '$lib/i18n';
  import { KNOWN, shortId } from '$lib/utils/collaboration';

  interface Props {
    owner: string;
    repo: string;
    taskId: string;
    taskVersion: number;
    sessionLabel: (id: string | null) => string;
    taskHref: (id: string) => string;
    deps: DependencyList | null;
    depsError: string;
    overlaps: OverlapItem[];
    overlapsCursor: string | null;
    overlapsLoading: boolean;
    overlapsError: string;
    onDepsChanged: () => void;
    onLoadMoreOverlaps: () => void;
  }

  let {
    owner,
    repo,
    taskId,
    taskVersion,
    sessionLabel,
    taskHref,
    deps,
    depsError,
    overlaps,
    overlapsCursor,
    overlapsLoading,
    overlapsError,
    onDepsChanged,
    onLoadMoreOverlaps,
  }: Props = $props();

  const t = createT();
</script>

<SectionCard title={t('collab.deps.title')} note={t('collab.deps.note')} error={depsError}>
  {#if deps}
    <DependenciesEditor {owner} {repo} {taskId} {deps} onChanged={onDepsChanged} />
  {/if}
</SectionCard>

<SectionCard
  title={t('collab.overlaps.title')}
  note={t('collab.overlaps.note')}
  loading={overlapsLoading && overlaps.length === 0}
  error={overlapsError}
>
  {#if overlaps.length === 0}
    <p class="muted">{t('collab.overlaps.none')}</p>
  {:else}
    <ul class="list">
      {#each overlaps as o (o.task_id)}
        <li>
          <div class="row">
            <a class="grow mono" href={taskHref(o.task_id)}>{shortId(o.task_id)}</a>
            <StatusBadge value={o.status} prefix="collab.task_status" known={KNOWN.taskStatus} />
            <StatusBadge
              value={o.confidence}
              prefix="collab.confidence"
              known={KNOWN.confidence}
              warn={['declaration_stale']}
            />
            {#if o.owner_state}
              <StatusBadge value={o.owner_state} prefix="collab.session_state" known={KNOWN.sessionState} good={['online']} />
            {/if}
          </div>
          {#if o.branch}<p class="muted mono text">{o.branch}</p>{/if}
          <ul class="paths">
            {#each o.overlaps as p}
              <li class="mono text">
                {p.mine} ⟷ {p.theirs}
                <span class="muted">({KNOWN.overlapReason.includes(p.reason as never) ? t(`collab.overlap_reason.${p.reason}`) : p.reason})</span>
              </li>
            {/each}
          </ul>
          {#if o.overlaps_truncated}<p class="muted">{t('collab.truncated')}</p>{/if}
        </li>
      {/each}
    </ul>
  {/if}
  {#if overlapsCursor}
    <Button size="sm" disabled={overlapsLoading} onclick={onLoadMoreOverlaps}>{t('collab.load_more')}</Button>
  {/if}
</SectionCard>

<SectionCard title={t('collab_decisions.wp.title')} note={t('collab_decisions.wp.note')}>
  <WorkPackagesCard {owner} {repo} {taskId} />
</SectionCard>

<SectionCard title={t('collab_relations.takeovers.title')} note={t('collab_relations.takeovers.note')}>
  <TakeoversCard {owner} {repo} {taskId} refreshKey={taskVersion} {sessionLabel} />
</SectionCard>

<style>
  .muted { color: var(--text-muted); font-size: 12px; margin: 2px 0; }
  .text { overflow-wrap: anywhere; min-width: 0; }
  .mono { font-family: var(--font-mono); font-size: 12px; }
  .grow { flex: 1 1 200px; min-width: 0; }
  .row { display: flex; align-items: center; gap: 8px; flex-wrap: wrap; }
  .list { list-style: none; margin: 0 0 8px; padding: 0; }
  .list > li { padding: 8px 0; border-top: 1px solid var(--border-light); }
  .list > li:first-child { border-top: none; }
  .paths { margin: 2px 0; padding-left: 16px; width: 100%; }
</style>
