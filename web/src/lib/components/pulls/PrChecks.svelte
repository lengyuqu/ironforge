<script lang="ts">
  import { pipelines } from '$lib/api/client.svelte';
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import PipelineBadge from '$lib/components/PipelineBadge.svelte';
  import { createT } from '$lib/i18n';
  import type { Pipeline } from '$lib/types/entities';
  import { toErrorMessage } from '$lib/utils/error';
  import { createLatest } from '$lib/utils/latest';
  import { isFailed } from '$lib/utils/pipelineStatus';

  let { owner, repo, number, headSha }: { owner: string; repo: string; number: number; headSha: string } = $props();
  const t = createT();
  const latest = createLatest();
  let runs = $state<Pick<Pipeline, 'id' | 'status'>[]>([]);
  let loading = $state(true);
  let error = $state('');

  $effect(() => {
    headSha;
    void loadRuns();
    return latest.invalidate;
  });

  async function loadRuns() {
    const current = latest.begin();
    loading = true;
    error = '';
    try {
      const result = await pipelines.listForPull(owner, repo, number, current.signal);
      if (current()) runs = result;
    } catch (e) {
      if (current()) error = toErrorMessage(e);
    } finally {
      if (current()) loading = false;
    }
  }
</script>

<section class="checks surface" aria-label={t('pipeline.pull_checks')}>
  <header>
    <h2>{t('pipeline.pull_checks')}</h2>
    <code>{headSha.slice(0, 7)}</code>
    <button type="button" class="btn-secondary btn-sm" onclick={loadRuns} disabled={loading}>{t('pipeline.refresh_runs')}</button>
  </header>
  {#if loading}
    <p role="status">{t('common.loading')}</p>
  {:else if error}
    <ErrorBanner message={error} />
  {:else if runs.length}
    <ul>
      {#each runs as run (run.id)}
        <li>
          <PipelineBadge status={run.status} />
          <a href={`/${owner}/${repo}/pipelines?run=${run.id}&pr=${number}${isFailed(run.status) ? '&failed=1' : ''}`}>
            {t(isFailed(run.status) ? 'pipeline.open_failure' : 'pipeline.detail_title', { id: run.id })}
          </a>
        </li>
      {/each}
    </ul>
  {:else}
    <p>{t('pipeline.no_head_runs')}</p>
  {/if}
</section>

<style>
  .checks { padding: 12px 16px; }
  header, li { display: flex; align-items: center; flex-wrap: wrap; gap: 10px; }
  h2 { margin: 0; font-size: 16px; }
  header button { margin-inline-start: auto; }
  ul { margin: 12px 0 0; padding: 0; display: grid; gap: 8px; list-style: none; }
  p { margin: 8px 0 0; color: var(--text-secondary); }
</style>
