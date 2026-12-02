<script lang="ts">
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import LoadingState from '$lib/components/LoadingState.svelte';
  import EmptyState from '$lib/components/EmptyState.svelte';
  import { createT } from '$lib/i18n';
  import { confirmDialog } from '$lib/components/confirm.svelte';
  import { timeTracking } from '$lib/api/client.svelte';
  import { toErrorMessage } from '$lib/utils/error';
  import { onDestroy } from 'svelte';
  import type { TimeEntry } from '$lib/types/entities';

  const t = createT();
  let {
    owner,
    repo,
    issueNumber,
    entries,
    loading,
    currentPage,
    totalPages,
    onPageChange,
    onRefresh,
    canDelete = true,
  }: {
    owner: string;
    repo: string;
    issueNumber: number;
    entries: TimeEntry[];
    loading: boolean;
    currentPage: number;
    totalPages: number;
    onPageChange: (page: number) => void;
    onRefresh: () => void | Promise<void>;
    canDelete?: boolean;
  } = $props();

  let deletingId = $state<number | null>(null);
  let error = $state('');
  let active = true;
  onDestroy(() => { active = false; });

  function fmtMinutes(m: number): string {
    if (m < 60) return `${m}m`;
    const h = Math.floor(m / 60);
    const rem = m % 60;
    return rem > 0 ? `${h}h ${rem}m` : `${h}h`;
  }

  async function handleDelete(id: number) {
    if (!canDelete || deletingId !== null) return;
    deletingId = id;
    try {
      if (!(await confirmDialog({ variant: 'danger', message: t('confirm.time_entry_delete') })) || !active || !canDelete) return;
      error = '';
      await timeTracking.delete(owner, repo, issueNumber, id);
      if (active) await onRefresh();
    } catch (e) {
      error = toErrorMessage(e, t('time_tracking.delete_failed'));
    } finally {
      deletingId = null;
    }
  }
</script>

{#if error}
  <ErrorBanner message={error} />
{/if}

{#if loading}
  <LoadingState compact />
{:else if entries.length === 0}
  <EmptyState title={t('time_tracking.empty')} />
{:else}
  <div class="entries-scroll">
  <table class="entries-table">
    <thead>
      <tr>
        <th>{t('time_tracking.col_duration')}</th>
        <th>{t('time_tracking.note')}</th>
        <th>{t('time_tracking.col_logged')}</th>
        {#if canDelete}<th></th>{/if}
      </tr>
    </thead>
    <tbody>
      {#each entries as entry (entry.id)}
        <tr>
          <td class="dur-cell">{fmtMinutes(entry.duration_minutes)}</td>
          <td class="note-cell">{entry.description || '—'}</td>
          <td class="date-cell">{entry.created_at?.slice(0, 10) || ''}</td>
          {#if canDelete}<td class="act-cell">
            <button
              class="btn-danger btn-sm"
              onclick={() => handleDelete(entry.id)}
              disabled={deletingId !== null}
            >
              {deletingId === entry.id ? '…' : t('common.delete')}
            </button>
          </td>{/if}
        </tr>
      {/each}
    </tbody>
  </table>
  </div>

  {#if totalPages > 1}
    <div class="pagination">
      <button
        class="btn-outline"
        disabled={currentPage <= 1}
        onclick={() => onPageChange(currentPage - 1)}
      >
        {t('common.previous')}
      </button>
      <span>{currentPage} / {totalPages}</span>
      <button
        class="btn-outline"
        disabled={currentPage >= totalPages}
        onclick={() => onPageChange(currentPage + 1)}
      >
        {t('common.next')}
      </button>
    </div>
  {/if}
{/if}

<style>
  .entries-scroll { overflow-x: auto; }

  .entries-table {
    width: 100%;
    border-collapse: collapse;
    font-size: 14px;
  }

  .entries-table th {
    text-align: left;
    padding: 6px 12px;
    border-bottom: 2px solid var(--border);
    color: var(--text-secondary);
    font-size: 11px;
    font-weight: 600;
    text-transform: uppercase;
  }

  .entries-table td {
    padding: 8px 12px;
    border-bottom: 1px solid var(--border);
  }

  .dur-cell {
    font-weight: 600;
    white-space: nowrap;
  }

  .note-cell {
    max-width: 300px;
    overflow-wrap: anywhere;
  }

  .date-cell {
    white-space: nowrap;
    color: var(--text-muted);
    font-size: 12px;
  }

  .act-cell {
    text-align: right;
  }

  .pagination {
    display: flex;
    align-items: center;
    justify-content: center;
    gap: 16px;
    margin-top: 20px;
  }

  .pagination span {
    font-size: 13px;
    color: var(--text-secondary);
  }

</style>
