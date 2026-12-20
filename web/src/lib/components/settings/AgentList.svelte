<script lang="ts">
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import LoadingState from '$lib/components/LoadingState.svelte';
  import EmptyState from '$lib/components/EmptyState.svelte';
  import { confirmDialog } from '$lib/components/confirm.svelte';
  import { agents, type AgentInfo } from '$lib/api/client.svelte';
  import { toErrorMessage } from '$lib/utils/error';
  import { createT } from '$lib/i18n';

  const t = createT();

  let {
    agentList,
    loading,
    onRefresh,
    onManageTokens,
  }: {
    agentList: AgentInfo[];
    loading: boolean;
    onRefresh: () => void | Promise<void>;
    onManageTokens: (agent: AgentInfo) => void;
  } = $props();

  let busyUsername = $state<string | null>(null);
  let error = $state('');
  let editing = $state<string | null>(null);
  let draft = $state('');

  async function toggleActive(agent: AgentInfo) {
    try {
      busyUsername = agent.username;
      error = '';
      await agents.update(agent.username, { is_active: !agent.is_active });
      await onRefresh();
    } catch (err) {
      error = toErrorMessage(err, t('settings.agents.update_failed'));
    } finally {
      busyUsername = null;
    }
  }

  function startEdit(agent: AgentInfo) {
    editing = agent.username;
    draft = agent.description ?? '';
  }

  async function saveDescription(agent: AgentInfo) {
    try {
      busyUsername = agent.username;
      error = '';
      await agents.update(agent.username, { description: draft.trim() });
      editing = null;
      await onRefresh();
    } catch (err) {
      error = toErrorMessage(err, t('settings.agents.update_failed'));
    } finally {
      busyUsername = null;
    }
  }

  async function removeAgent(agent: AgentInfo) {
    if (
      !(await confirmDialog({
        variant: 'danger',
        message: t('settings.agents.delete_confirm', { name: agent.username }),
      }))
    )
      return;
    try {
      busyUsername = agent.username;
      error = '';
      await agents.remove(agent.username);
      await onRefresh();
    } catch (err) {
      error = toErrorMessage(err, t('settings.agents.delete_failed'));
    } finally {
      busyUsername = null;
    }
  }

  function formatDate(value: string) {
    const date = new Date(value);
    return Number.isNaN(date.getTime()) ? value : date.toLocaleDateString();
  }
</script>

<section class="settings-section">
  <h2>{t('settings.agents.list_title')}</h2>

  {#if error}
    <ErrorBanner message={error} />
  {/if}

  {#if loading}
    <LoadingState />
  {:else if agentList.length === 0}
    <EmptyState title={t('settings.agents.empty')} description={t('settings.agents.empty_hint')} />
  {:else}
    <div class="table-wrap">
      <table>
        <thead>
          <tr>
            <th>{t('settings.agents.col_name')}</th>
            <th>{t('settings.agents.col_description')}</th>
            <th>{t('settings.agents.col_status')}</th>
            <th>{t('settings.agents.col_created')}</th>
            <th></th>
          </tr>
        </thead>
        <tbody>
          {#each agentList as agent (agent.id)}
            <tr>
              <td><code>{agent.username}</code></td>
              <td class="description-cell">
                {#if editing === agent.username}
                  <input
                    bind:value={draft}
                    maxlength="500"
                    aria-label={t('settings.agents.edit_description')}
                    disabled={busyUsername === agent.username}
                  />
                  <div class="inline-actions">
                    <button
                      type="button"
                      class="btn btn-sm btn-primary"
                      disabled={busyUsername === agent.username}
                      onclick={() => saveDescription(agent)}
                    >
                      {t('settings.agents.save_description')}
                    </button>
                    <button type="button" class="btn btn-sm btn-ghost" onclick={() => (editing = null)}>
                      {t('settings.agents.cancel')}
                    </button>
                  </div>
                {:else}
                  <button type="button" class="link-button" onclick={() => startEdit(agent)}>
                    {agent.description || t('settings.agents.edit_description')}
                  </button>
                {/if}
              </td>
              <td>
                <span class="status-pill" class:inactive={!agent.is_active}>
                  {agent.is_active ? t('settings.agents.status_active') : t('settings.agents.status_inactive')}
                </span>
              </td>
              <td>{formatDate(agent.created_at)}</td>
              <td class="actions">
                <button type="button" class="btn btn-sm btn-secondary" onclick={() => onManageTokens(agent)}>
                  {t('settings.agents.manage_tokens')}
                </button>
                <button
                  type="button"
                  class="btn btn-sm btn-secondary"
                  disabled={busyUsername === agent.username}
                  onclick={() => toggleActive(agent)}
                >
                  {agent.is_active ? t('settings.agents.deactivate') : t('settings.agents.activate')}
                </button>
                <button
                  type="button"
                  class="btn btn-sm btn-danger"
                  disabled={busyUsername === agent.username}
                  onclick={() => removeAgent(agent)}
                >
                  {busyUsername === agent.username ? t('settings.agents.deleting') : t('settings.agents.delete')}
                </button>
              </td>
            </tr>
          {/each}
        </tbody>
      </table>
    </div>
  {/if}
</section>

<style>
  h2 {
    margin: 0 0 16px;
  }

  .table-wrap {
    overflow-x: auto;
  }

  table {
    width: 100%;
    border-collapse: collapse;
  }

  th,
  td {
    padding: 10px 12px;
    border-bottom: 1px solid var(--border);
    text-align: left;
    vertical-align: middle;
  }

  th {
    color: var(--text-secondary);
    font-size: 12px;
    font-weight: 600;
    text-transform: uppercase;
  }

  .description-cell {
    max-width: 320px;
  }

  .description-cell input {
    width: 100%;
  }

  .inline-actions {
    display: flex;
    gap: 8px;
    margin-top: 6px;
  }

  .link-button {
    padding: 0;
    border: none;
    background: none;
    color: var(--text-secondary);
    font: inherit;
    text-align: left;
    cursor: pointer;
  }

  .link-button:hover {
    color: var(--accent);
    text-decoration: underline;
  }

  .status-pill {
    display: inline-block;
    padding: 2px 8px;
    border-radius: 999px;
    font-size: 12px;
    background: rgba(63, 185, 80, 0.15);
    color: var(--green);
  }

  .status-pill.inactive {
    background: rgba(248, 81, 73, 0.15);
    color: var(--red);
  }

  .actions {
    display: flex;
    gap: 8px;
    justify-content: flex-end;
    flex-wrap: wrap;
  }
</style>