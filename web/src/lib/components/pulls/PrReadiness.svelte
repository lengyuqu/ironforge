<script lang="ts">
  // Merge-readiness panel: the structured answer to "what stands between this
  // pull request and a merge" — conflicts, branch-protection gates, required
  // checks — plus the one action that clears the common "base moved on" case.
  import { pulls, type GateResult, type MergeReadiness } from '$lib/api/pulls';
  import { createT } from '$lib/i18n';
  import { toast } from '$lib/components/toast.svelte';
  import { createLatest } from '$lib/utils/latest';
  import { toErrorMessage } from '$lib/utils/error';
  import type { MergeMethod } from '$lib/types/entities';

  interface Props {
    canMergeNow?: boolean;
    methods?: MergeMethod[];
    strategy?: MergeMethod;
    owner: string;
    repo: string;
    prNumber: number;
    /** Re-read the readiness answer after an action changed the branches. */
    onChanged?: () => void | Promise<void>;
  }

  let {
    canMergeNow = $bindable(false),
    strategy = $bindable<MergeMethod>('merge'),
    methods = ['merge', 'squash', 'rebase'],
    owner, repo, prNumber, onChanged,
  }: Props = $props();

  const t = createT();
  const gateOrder: Record<GateResult, number> = {
    FAIL: 0,
    UNKNOWN: 1,
    WARN: 2,
    PASS: 3,
    NOT_APPLICABLE: 4,
  };

  // Gate codes describe failure conditions even when the check passed.
  const gateLabels = $derived({
    FAIL: t('pulls.readiness.failed'),
    UNKNOWN: t('pulls.readiness.unknown'),
    WARN: t('pulls.readiness.warning'),
    PASS: t('pulls.readiness.passed'),
    NOT_APPLICABLE: t('pulls.readiness.not_applicable'),
  } satisfies Record<GateResult, string>);

  let readiness = $state<MergeReadiness | null>(null);
  let loading = $state(true);
  let error = $state('');
  let updating = $state(false);

  const latest = createLatest();
  $effect(() => {
    void load(strategy);
    return latest.invalidate;
  });

  async function load(current: string) {
    const isCurrent = latest.begin();
    try {
      canMergeNow = false;
      loading = true;
      error = '';
      readiness = null;
      const result = await pulls.mergeReadiness(owner, repo, prNumber, current);
      if (isCurrent()) {
        readiness = result;
        canMergeNow = result.ready === true;
      }
    } catch (e) {
      if (!isCurrent()) return;
      error = toErrorMessage(e, t('pulls.readiness.load_failed'));
      readiness = null;
    } finally {
      if (isCurrent()) loading = false;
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

  const gates = $derived([...(readiness?.gates ?? [])].sort(
    (a, b) => gateOrder[a.result] - gateOrder[b.result],
  ));
  // A gate already renders its reason code alongside its detail.
  const otherReasons = $derived(
    readiness?.ready_reason.filter((code) => !gates.some((gate) => gate.code === code)) ?? [],
  );
  const canUpdateBranch = $derived(
    !!readiness?.head?.sha && readiness.actions?.some(
      (action) => action.method === 'POST' && action.path.endsWith('/update-branch'),
    ) === true,
  );
</script>

<section class="readiness-box" aria-live="polite">
  <header class="readiness-head">
    <h3>{t('pulls.readiness.title')}</h3>
    <select aria-label={t('pulls.readiness.strategy')} value={strategy}
      onchange={(event) => strategy = event.currentTarget.value as MergeMethod}>
      {#each methods as method}
        <option value={method}>{t(`pulls.merge.strategy.${method}`)}</option>
      {/each}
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

    {#if otherReasons.length}
      <ul class="reasons">
        {#each otherReasons as code (code)}
          <li><code>{code}</code></li>
        {/each}
      </ul>
    {/if}

    {#if gates.length}
      <ul class="gate-list">
        {#each gates as gate (`${gate.gate}:${gate.code}`)}
          <li
            class="gate"
            class:fail={gate.result === 'FAIL'}
            class:unknown={gate.result === 'UNKNOWN'}
            class:warn={gate.result === 'WARN'}
          >
            <span class="gate-code">
              <strong>{gateLabels[gate.result] ?? gate.result}</strong>
              <code>{gate.code}</code>
            </span>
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
  {#if !loading && !canMergeNow}
    <button type="button" class="btn btn-secondary" disabled={updating} onclick={() => load(strategy)}>
      {t('pulls.readiness.recheck')}
    </button>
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

  .gate-code {
    overflow-wrap: anywhere;
  }

  .gate-code strong {
    margin-inline-end: 6px;
  }

  .readiness-box > button {
    margin-top: 10px;
  }

  .gate.fail .gate-code {
    color: var(--red);
  }

  .gate.unknown .gate-code,
  .gate.warn .gate-code {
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
