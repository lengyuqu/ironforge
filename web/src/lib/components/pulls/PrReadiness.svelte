<script lang="ts">
  // Merge-readiness panel: the structured answer to "what stands between this
  // pull request and a merge" — conflicts, branch-protection gates, required
  // checks — plus the one action that clears the common "base moved on" case.
  import { pulls, type MergeReadiness } from '$lib/api/pulls';
  import { createT } from '$lib/i18n';
  import { toast } from '$lib/components/toast.svelte';
  import { toErrorMessage } from '$lib/utils/error';

  interface Props {
    owner: string;
    repo: string;
    prNumber: number;
    /** Re-read the readiness answer after an action changed the branches. */
    onChanged?: () => void | Promise<void>;
  }

  let { owner, repo, prNumber, onChanged }: Props = $props();

  const t = createT();

  let strategy = $state('merge');
  let readiness = $state<MergeReadiness | null>(null);
  let loading = $state(true);
  let error = $state('');
  let updating = $state(false);

  $effect(() => {
    void load(strategy);
  });

  async function load(current: string) {
    try {
      loading = true;
      error = '';
      readiness = await pulls.mergeReadiness(owner, repo, prNumber, current);
    } catch (e) {
      error = toErrorMessage(e, t('pulls.readiness.load_failed'));
      readiness = null;
    } finally {
      loading = false;
    }
  }

  async function updateBranch() {
    const headSha = readiness?.head?.sha;
    if (!headSha) return;
    try {
      updating = true;
      await pulls.updateBranch(owner, repo, prNumber, headSha);
      toast.success(t('pulls.readiness.updated'));
      await load(strategy);
      await onChanged?.();
    } catch (e) {
      toast.error(toErrorMessage(e));
    } finally {
      updating = false;
    }
  }

  const failing = $derived((readiness?.gates ?? []).filter((gate) => gate.result === 'fail'));
  const unknown = $derived((readiness?.gates ?? []).filter((gate) => gate.result === 'unknown'));
  const passed = $derived((readiness?.gates ?? []).filter((gate) => gate.result === 'pass'));
  const canUpdateBranch = $derived(
    Boolean(readiness?.head?.sha) &&
      readiness?.merge?.head_contains_base === false &&
      readiness?.state === 'open',
  );
</script>

<section class="readiness-box" aria-live="polite">
  <header class="readiness-head">
    <h3>{t('pulls.readiness.title')}</h3>
    <select bind:value={strategy} aria-label={t('pulls.readiness.strategy')} onchange={() => load(strategy)}>
      <option value="merge">{t('pulls.merge.strategy.merge')}</option>
      <option value="squash">{t('pulls.merge.strategy.squash')}</option>
      <option value="rebase">{t('pulls.merge.strategy.rebase')}</option>
    </select>
  </header>

  {#if error}
    <p class="readiness-error" role="alert">{error}</p>
  {:else if loading && !readiness}
    <p class="readiness-muted">{t('common.loading')}</p>
  {:else if readiness}
    <div class="verdict" class:ready={readiness.ready === true} class:blocked={readiness.ready === false} class:unknown={readiness.ready === null}>
      {#if readiness.ready === true}
        {t('pulls.readiness.ready')}
      {:else if readiness.ready === false}
        {t('pulls.readiness.blocked')}
      {:else}
        {t('pulls.readiness.undetermined')}
      {/if}
    </div>

    {#if readiness.ready_reason.length}
      <ul class="reasons">
        {#each readiness.ready_reason as code (code)}
          <li><code>{code}</code></li>
        {/each}
      </ul>
    {/if}

    {#if failing.length || unknown.length || passed.length}
      <ul class="gate-list">
        {#each [...failing, ...unknown, ...passed] as gate (gate.code + gate.gate)}
          <li class="gate" class:fail={gate.result === 'fail'} class:unknown={gate.result === 'unknown'}>
            <span class="gate-code"><code>{gate.code}</code></span>
            {#if gate.detail}<span class="gate-detail">{gate.detail}</span>{/if}
          </li>
        {/each}
      </ul>
    {/if}

    {#if readiness.unavailable.length}
      <p class="readiness-muted">
        {t('pulls.readiness.not_judged', { count: readiness.unavailable.length })}
      </p>
    {/if}

    {#if canUpdateBranch}
      <button type="button" class="btn btn-secondary" disabled={updating} onclick={updateBranch}>
        {updating ? t('pulls.readiness.updating') : t('pulls.readiness.update_branch')}
      </button>
    {/if}
  {/if}
</section>

<style>
  .readiness-box {
    margin-bottom: 16px;
    padding: 14px 16px;
    background: var(--bg-secondary);
    border: 1px solid var(--border);
    border-radius: var(--radius);
  }

  .readiness-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    margin-bottom: 10px;
  }

  .readiness-head h3 {
    margin: 0;
    font-size: 14px;
  }

  .verdict {
    padding: 6px 10px;
    border-radius: var(--radius);
    font-size: 13px;
    font-weight: 600;
  }

  .verdict.ready {
    background: rgba(63, 185, 80, 0.15);
    color: var(--green);
  }

  .verdict.blocked {
    background: rgba(248, 81, 73, 0.15);
    color: var(--red);
  }

  .verdict.unknown {
    background: rgba(210, 153, 34, 0.15);
    color: var(--yellow, #d29922);
  }

  .reasons {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
    margin: 10px 0 0;
    padding: 0;
    list-style: none;
    font-size: 12px;
  }

  .gate-list {
    display: flex;
    flex-direction: column;
    gap: 4px;
    margin: 10px 0 0;
    padding: 0;
    list-style: none;
    font-size: 12px;
  }

  .gate {
    display: flex;
    gap: 8px;
    flex-wrap: wrap;
    color: var(--text-secondary);
  }

  .gate.fail .gate-code code {
    color: var(--red);
  }

  .gate.unknown .gate-code code {
    color: var(--yellow, #d29922);
  }

  .readiness-muted {
    margin: 6px 0;
    color: var(--text-muted);
    font-size: 12px;
  }

  .readiness-error {
    margin: 6px 0;
    color: var(--red);
    font-size: 13px;
  }
</style>