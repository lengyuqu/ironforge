<script lang="ts">
  // The AI context of a pull request: the one call an agent makes to pick the
  // work up — metadata, latest CI result with failure summaries, unresolved
  // threads, changed files — cut to a token budget. Collapsed by default: this
  // is an agent-facing view, not part of the review flow.
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import LoadingState from '$lib/components/LoadingState.svelte';
  import { pulls, type AiPrContext } from '$lib/api/pulls';
  import { toErrorMessage } from '$lib/utils/error';
  import { createT } from '$lib/i18n';

  interface Props {
    owner: string;
    repo: string;
    prNumber: number;
  }

  let { owner, repo, prNumber }: Props = $props();

  const t = createT();

  let open = $state(false);
  let context = $state<AiPrContext | null>(null);
  let loading = $state(false);
  let error = $state('');
  let copied = $state(false);

  async function load() {
    if (context) return;
    try {
      loading = true;
      error = '';
      context = await pulls.aiContext(owner, repo, prNumber);
    } catch (e) {
      error = toErrorMessage(e, t('pulls.ai_context.load_failed'));
      context = null;
    } finally {
      loading = false;
    }
  }

  function toggle() {
    open = !open;
    if (open) void load();
  }

  async function copy() {
    if (!context) return;
    await navigator.clipboard.writeText(JSON.stringify(context, null, 2));
    copied = true;
  }
</script>

<section class="ai-context-box">
  <button type="button" class="ai-context-toggle" aria-expanded={open} onclick={toggle}>
    {t('pulls.ai_context.title')}
    <span class="ai-context-hint">{t('pulls.ai_context.hint')}</span>
  </button>

  {#if open}
    <div class="ai-context-body">
      {#if error}
        <ErrorBanner message={error} />
      {:else if loading}
        <LoadingState compact />
      {:else if context}
        <p class="entry-meta">
          {t('pulls.ai_context.budget', {
            used: context.budget.estimated_tokens_used,
            requested: context.budget.requested_tokens,
          })}
        </p>
        <ul class="counts">
          <li>{t('pulls.ai_context.changed_files', { count: context.counts.changed_files })}</li>
          <li>{t('pulls.ai_context.unresolved', { count: context.counts.unresolved_comments })}</li>
          <li>{t('pulls.ai_context.reviews', { count: context.counts.reviews })}</li>
        </ul>

        {#if context.ci?.pipeline}
          <p class="entry-meta">
            {t('pulls.ai_context.ci', {
              status: context.ci.pipeline.status,
              failed: context.ci.failed_jobs_total ?? 0,
            })}
          </p>
          {#if context.ci.failed_jobs && context.ci.failed_jobs.length > 0}
            <ul class="failed-jobs">
              {#each context.ci.failed_jobs as job (job.id)}
                <li>
                  <strong>{job.name}</strong>
                  {#if job.failure_summary}<span class="meta">{job.failure_summary}</span>{/if}
                </li>
              {/each}
            </ul>
          {/if}
        {:else if context.ci?.note}
          <p class="entry-meta">{context.ci.note}</p>
        {/if}

        {#if context.truncated.length > 0}
          <p class="field-hint">
            {t('pulls.ai_context.truncated', { sections: context.truncated.join(', ') })}
          </p>
        {/if}

        <p class="field-hint">{t('pulls.ai_context.not_evaluated')}</p>
        <ul class="not-evaluated">
          {#each context.not_evaluated as item (item)}
            <li><code>{item}</code></li>
          {/each}
        </ul>

        <button type="button" class="btn btn-sm btn-secondary" onclick={copy}>
          {copied ? t('common.copied') : t('pulls.ai_context.copy')}
        </button>
      {/if}
    </div>
  {/if}
</section>

<style>
  .ai-context-box {
    margin-bottom: 16px;
    border: 1px solid var(--border);
    border-radius: var(--radius);
    background: var(--bg-secondary);
  }

  .ai-context-toggle {
    display: flex;
    align-items: baseline;
    gap: 10px;
    width: 100%;
    padding: 10px 14px;
    border: none;
    background: none;
    color: var(--text-primary);
    font: inherit;
    font-weight: 600;
    text-align: left;
    cursor: pointer;
  }

  .ai-context-hint {
    color: var(--text-muted);
    font-size: 12px;
    font-weight: 400;
  }

  .ai-context-body {
    padding: 0 14px 14px;
    font-size: 13px;
  }

  .counts {
    display: flex;
    gap: 14px;
    flex-wrap: wrap;
    margin: 6px 0;
    padding: 0;
    list-style: none;
    color: var(--text-secondary);
    font-size: 12px;
  }

  .failed-jobs,
  .not-evaluated {
    display: flex;
    flex-direction: column;
    gap: 4px;
    margin: 6px 0;
    padding: 0;
    list-style: none;
    font-size: 12px;
  }

  .failed-jobs .meta {
    display: block;
    color: var(--text-muted);
  }

  .entry-meta {
    margin: 6px 0;
    color: var(--text-secondary);
    font-size: 12px;
  }
</style>