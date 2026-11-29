<script lang="ts">
  import type { Diagnosis } from '$lib/api/collaboration';
  import Button from '$lib/components/Button.svelte';
  import BudgetCard from '$lib/components/collaboration/BudgetCard.svelte';
  import SectionCard from '$lib/components/collaboration/SectionCard.svelte';
  import StatusBadge from '$lib/components/collaboration/StatusBadge.svelte';
  import { createT } from '$lib/i18n';
  import { KNOWN } from '$lib/utils/collaboration';

  interface Props {
    owner: string;
    repo: string;
    taskId: string;
    diagnosis: Diagnosis | null;
    diagnosisLoading: boolean;
    diagnosisError: string;
    onRunDiagnostics: () => void;
  }

  let {
    owner,
    repo,
    taskId,
    diagnosis,
    diagnosisLoading,
    diagnosisError,
    onRunDiagnostics,
  }: Props = $props();

  const t = createT();
</script>

<SectionCard title={t('collab_relations.budget.title')} note={t('collab_relations.budget.note')}>
  <BudgetCard {owner} {repo} {taskId} />
</SectionCard>

<SectionCard title={t('collab.diag.title')} note={t('collab.diag.note')} error={diagnosisError} loading={diagnosisLoading}>
  {#if !diagnosis}
    <Button size="sm" onclick={onRunDiagnostics}>{t('collab.diag.run')}</Button>
  {:else}
    {#if diagnosis.findings.length === 0}
      <p class="muted">{t('collab.diag.none')}</p>
    {/if}
    <ul class="list">
      {#each diagnosis.findings as f}
        <li>
          <div class="row">
            <StatusBadge value={f.severity} prefix="collab.severity" known={KNOWN.severity} warn={['attention']} />
            <StatusBadge value={f.confidence} prefix="collab.confidence" known={KNOWN.confidence} good={['established']} />
            <code>{f.code}</code>
          </div>
          <p class="text">{f.statement}</p>
        </li>
      {/each}
    </ul>
    <p class="muted">{t('collab.diag.not_covered')}</p>
    <ul class="paths">
      {#each diagnosis.not_covered as n}<li class="muted text">{n}</li>{/each}
    </ul>
    <Button size="sm" onclick={onRunDiagnostics}>{t('collab.diag.rerun')}</Button>
  {/if}
</SectionCard>

<style>
  .muted { color: var(--text-muted); font-size: 12px; margin: 2px 0; }
  .text { overflow-wrap: anywhere; min-width: 0; }
  .row { display: flex; align-items: center; gap: 8px; flex-wrap: wrap; }
  .list { list-style: none; margin: 0 0 8px; padding: 0; }
  .list > li { padding: 8px 0; border-top: 1px solid var(--border-light); }
  .list > li:first-child { border-top: none; }
  .paths { margin: 2px 0; padding-left: 16px; width: 100%; }
  code { font-family: var(--font-mono); font-size: 12px; }
</style>
