<script lang="ts">
  import { confirmDialog } from '$lib/components/confirm.svelte';
  import { imports, type ImportTask } from '$lib/api/client.svelte';
  import { importFailures } from '$lib/api/imports';
  import { toast } from '$lib/components/toast.svelte';
  import { toErrorMessage } from '$lib/utils/error';
  import { createT, formatDateTime } from '$lib/i18n';

  const t = createT();

  let {
    tasks,
    onDeleted,
    onRetried,
  }: {
    tasks: ImportTask[];
    onDeleted: (id: number) => void;
    onRetried?: (task: ImportTask) => void;
  } = $props();

  let deletingId = $state<number | null>(null);
  let retryingId = $state<number | null>(null);

  function taskHref(task: ImportTask): string {
    return `/${encodeURIComponent(task.target_owner)}/${encodeURIComponent(task.target_name)}`;
  }

  async function deleteImport(task: ImportTask) {
    if (!(await confirmDialog({ variant: 'danger', message: t('confirm.import_delete') }))) return;
    deletingId = task.id;
    try {
      await imports.remove(task.id);
      toast.success(t('imports.deleted'));
      onDeleted(task.id);
    } catch (e) {
      toast.error(toErrorMessage(e, t('errors.delete_failed')));
    } finally {
      deletingId = null;
    }
  }

  async function retryImport(task: ImportTask) {
    retryingId = task.id;
    try {
      const updated = await imports.retry(task.id);
      onRetried?.(updated);
      toast.success(t('imports.retry_queued'));
    } catch (e) {
      toast.error(toErrorMessage(e, t('imports.retry_failed')));
    } finally {
      retryingId = null;
    }
  }
</script>

<div class="table-wrap">
  <table>
    <thead>
      <tr>
        <th>{t('imports.col.source')}</th>
        <th>{t('imports.col.target')}</th>
        <th>{t('imports.col.status')}</th>
        <th>{t('imports.col.progress')}</th>
        <th>{t('imports.col.updated')}</th>
        <th></th>
      </tr>
    </thead>
    <tbody>
      {#each tasks as task (task.id)}
        {@const failures = task.status === 'partial' ? importFailures(task.stats) : []}
        <tr>
          <td>
            <div class="source">
              <span class="platform">{task.platform}</span>
              <a href={task.source_url} target="_blank" rel="noreferrer">{task.source_url}</a>
            </div>
            {#if task.error}
              <div class="task-error">{task.error}</div>
            {/if}
            {#if failures.length}
              <details class="import-failures">
                <summary>{t('imports.failure_count', { count: failures.length })}</summary>
                <ul>
                  {#each failures as failure}
                    <li>
                      {t(`imports.failure_object.${failure.object}`, failure.object)}
                      {#if failure.source_number !== null}#{failure.source_number}{/if}
                      <span>· {t(`imports.failure_reason.${failure.reason}`, failure.reason)}</span>
                    </li>
                  {/each}
                </ul>
              </details>
            {/if}
          </td>
          <td><a href={taskHref(task)}>{task.target_owner}/{task.target_name}</a></td>
          <td><span class="status">{task.status === 'partial' ? t('imports.partial') : task.status}</span></td>
          <td>
            {task.progress}%
            {#if task.stage}
              <div class="muted small">{task.stage}</div>
            {/if}
          </td>
          <td>{formatDateTime(task.updated_at || task.created_at)}</td>
          <td class="row-actions">
            {#if task.platform === 'cnb' && failures.some((failure) => failure.reason !== 'invalid_number')}
              <button class="btn-secondary" type="button" disabled={retryingId !== null || deletingId === task.id} onclick={() => retryImport(task)}>{t('imports.retry')}</button>
            {/if}
            <button class="btn-danger" type="button" disabled={deletingId === task.id || retryingId === task.id} onclick={() => deleteImport(task)}>{t('common.delete')}</button>
          </td>
        </tr>
      {/each}
    </tbody>
  </table>
</div>

<style>
  .table-wrap {
    overflow-x: auto;
  }

  table {
    width: 100%;
    border-collapse: collapse;
    font-size: 13px;
  }

  th,
  td {
    padding: 10px 8px;
    border-bottom: 1px solid var(--border);
    text-align: left;
    vertical-align: top;
  }

  th {
    color: var(--text-secondary);
    font-weight: 600;
  }

  .source {
    display: grid;
    gap: 4px;
    min-width: 260px;
  }

  .platform,
  .status {
    width: fit-content;
    padding: 2px 6px;
    border: 1px solid var(--border);
    border-radius: 999px;
    color: var(--text-secondary);
    font-size: 11px;
    text-transform: uppercase;
  }

  .task-error {
    margin-top: 6px;
    color: var(--red);
  }

  .import-failures {
    margin-top: 6px;
  }

  .import-failures ul {
    max-height: 180px;
    overflow-y: auto;
  }

  .muted {
    color: var(--text-secondary);
  }

  .small {
    margin-top: 4px;
    font-size: 12px;
  }

  .row-actions {
    text-align: right;
  }

  button:disabled {
    opacity: 0.6;
    cursor: not-allowed;
  }
</style>
