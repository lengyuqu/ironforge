<script lang="ts">
  // Job log viewer modal — shows a job's log with live WebSocket streaming
  // status (Live / Reconnecting / Closed / error) and the job's if-condition.
  // Self-contained: owns the WebSocket connection and auto-scrolls.
  import { onMount, untrack } from 'svelte';
  import Modal from '$lib/components/Modal.svelte';
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import PipelineBadge from '$lib/components/PipelineBadge.svelte';
  import { connectJobLogWebSocket, disconnectJobLogWebSocket } from '$lib/api/client.svelte';
  import { createT } from '$lib/i18n';
  import { toast } from '$lib/components/toast.svelte';
  import { toErrorMessage } from '$lib/utils/error';
  import type { PipelineJob } from '$lib/types/entities';

  interface Props {
    job: PipelineJob;
    /** Set when the job fetch itself failed; shows the error instead of a log. */
    initialError?: string;
    onClose: () => void;
    onRerun?: (id: number) => Promise<void>;
  }

  let { job, initialError = '', onClose, onRerun }: Props = $props();

  const t = createT();

  // Snapshot the props once at mount: this modal is remounted per job, so
  // reacting to later prop changes is unnecessary.
  const initial = untrack(() => ({
    jobId: job.id,
    log: job.log || '',
    error: initialError,
  }));
  const failedToLoad = initial.error !== '';

  let logContent = $state(failedToLoad ? '' : initial.log);
  let logStreamStatus = $state<'idle' | 'connected' | 'reconnecting' | 'closed' | 'error'>(
    failedToLoad ? 'error' : 'idle',
  );
  let logStreamError = $state(failedToLoad ? initial.error : '');
  let logContentEl = $state<HTMLPreElement | null>(null);
  let rerunning = $state(false);
  let rerunError = $state('');
  let failureLines = $derived(job.failure_summary?.error_lines.length
    ? job.failure_summary.error_lines
    : job.failure_summary?.tail ?? []);

  async function copyFailure() {
    try {
      const code = job.failure_summary?.exit_code;
      const header = code == null ? job.name : `${job.name} (${t('pipeline.exit_code', { code })})`;
      await navigator.clipboard.writeText([header, ...failureLines].join('\n'));
      toast.success(t('common.copied'));
    } catch (e) {
      toast.error(toErrorMessage(e));
    }
  }

  async function rerun() {
    rerunning = true;
    rerunError = '';
    try {
      await onRerun?.(job.id);
    } catch (e) {
      rerunError = toErrorMessage(e);
    } finally {
      rerunning = false;
    }
  }

  function appendLogChunk(chunk: string) {
    if (!chunk) return;
    // The server inserts a separator between stored chunks. Match that layout
    // so initial logs, live chunks and catch-up chunks render identically.
    logContent = logContent ? `${logContent}\n${chunk}` : chunk;
    requestAnimationFrame(() => {
      if (logContentEl) {
        logContentEl.scrollTop = logContentEl.scrollHeight;
      }
    });
  }

  function startLogStream() {
    logStreamStatus = 'idle';
    logStreamError = '';
    // Resume from the lines already rendered so the server replays
    // only the log output the client has not seen yet (Q6.1).
    const since = initial.log ? initial.log.split('\n').length : 0;
    connectJobLogWebSocket(
      initial.jobId,
      appendLogChunk,
      (status) => {
        logStreamStatus = status;
      },
      () => {
        logStreamStatus = 'error';
        logStreamError = t('pipeline.log_connect_failed');
      },
      since,
    );
  }

  function close() {
    disconnectJobLogWebSocket();
    logStreamStatus = 'idle';
    logStreamError = '';
    onClose();
  }

  onMount(() => {
    if (failedToLoad) return;
    startLogStream();
    return () => disconnectJobLogWebSocket();
  });
</script>

<Modal open={true} onClose={close} class="modal-xl modal-job-log">
  {#snippet header(titleId)}
    <div class="log-header-content">
      <strong id={titleId}>{job.name || t('pipeline.job_log')}</strong>
      <PipelineBadge status={job.status} />
      {#if logStreamStatus === 'connected'}
        <span class="log-live connected">{t('pipeline.log_live')}</span>
      {:else if logStreamStatus === 'reconnecting'}
        <span class="log-live">{t('pipeline.log_reconnecting')}</span>
      {:else if logStreamStatus === 'closed'}
        <span class="log-live">{t('pipeline.log_closed')}</span>
      {:else if logStreamStatus === 'error'}
        <span class="log-live error">{logStreamError || t('pipeline.log_offline')}</span>
      {/if}
    </div>
  {/snippet}
  {#if job.failure_summary}
    <div class="failure-summary">
      <div class="log-header-content">
        <strong>{t('pipeline.failure_summary')}</strong>
        {#if job.failure_summary.exit_code != null}
          <span>{t('pipeline.exit_code', { code: job.failure_summary.exit_code })}</span>
        {/if}
        <button type="button" class="btn-secondary btn-sm" onclick={copyFailure}>{t('pipeline.copy_failure')}</button>
        {#if onRerun}
          <button type="button" class="btn-secondary btn-sm" disabled={rerunning} onclick={rerun}>{t('pipeline.rerun_job')}</button>
        {/if}
      </div>
      {#if rerunError}<ErrorBanner message={rerunError} />{/if}
      {#if failureLines.length}<pre>{failureLines.join('\n')}</pre>{/if}
    </div>
  {/if}
  {#if job.if_condition}
    <div class="log-condition">
      <span>{job.status === 'skipped' ? t('pipeline.condition_skipped') : t('pipeline.condition')}</span>
      <code>{job.if_condition}</code>
    </div>
  {/if}
  <!-- A focusable scroll region lets keyboard users scroll the log. -->
  <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
  <pre class="log-content" bind:this={logContentEl} tabindex="0" data-autofocus aria-label={t('pipeline.log')}><code>{logContent || '(no log output)'}</code></pre>
</Modal>

<style>
  :global(.modal-job-log .modal-body) {
    padding: 0;
    overflow: hidden;
    display: flex;
    flex-direction: column;
  }

  .log-header-content {
    display: flex;
    align-items: center;
    gap: 8px;
    flex-wrap: wrap;
    min-width: 0;
  }

  .failure-summary {
    padding: 12px 16px;
    border-bottom: 1px solid var(--border);
  }

  .failure-summary pre {
    margin: 8px 0 0;
    max-height: 9rem;
    overflow: auto;
    white-space: pre-wrap;
    overflow-wrap: anywhere;
  }

  .log-condition {
    align-items: baseline;
    background: var(--bg-secondary);
    border-bottom: 1px solid var(--border);
    color: var(--text-secondary);
    display: flex;
    font-size: 12px;
    gap: 10px;
    padding: 8px 16px;
  }
  .log-condition code { color: var(--text-primary); overflow-wrap: anywhere; }

  .log-live {
    font-size: 11px;
    color: var(--text-muted);
    border: 1px solid var(--border);
    border-radius: 999px;
    padding: 2px 8px;
  }
  .log-live.connected {
    color: var(--green);
    border-color: color-mix(in srgb, var(--green) 45%, var(--border));
  }
  .log-live.error {
    color: var(--red);
    border-color: color-mix(in srgb, var(--red) 45%, var(--border));
  }

  .log-content {
    overflow: auto;
    padding: 16px;
    margin: 0;
    font-size: 12px;
    line-height: 1.5;
    background: var(--bg-terminal);
    color: var(--text-primary);
    border-radius: 0 0 var(--radius-lg) var(--radius-lg);
    white-space: pre-wrap;
    word-break: break-all;
    max-height: 60vh;
  }
</style>
