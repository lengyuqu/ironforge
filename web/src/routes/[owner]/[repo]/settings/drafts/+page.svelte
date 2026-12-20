<script lang="ts">
  import { page } from '$app/state';
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import EmptyState from '$lib/components/EmptyState.svelte';
  import LoadingState from '$lib/components/LoadingState.svelte';
  import { confirmDialog } from '$lib/components/confirm.svelte';
  import { agentDrafts, type DraftNamespace } from '$lib/api/agentDrafts';
  import { createT } from '$lib/i18n';
  import { toErrorMessage } from '$lib/utils/error';
  import { createLatest } from '$lib/utils/latest';

  const t = createT();
  const latest = createLatest();

  const owner = $derived(page.params.owner!);
  const repo = $derived(page.params.repo!);

  let namespaces = $state<DraftNamespace[]>([]);
  let loading = $state(true);
  let error = $state('');
  let busyId = $state<number | null>(null);

  let prefix = $state('agent/');
  let ttlDays = $state(7);
  let creating = $state(false);
  let createError = $state('');

  $effect(() => {
    void load(owner, repo);
    return latest.invalidate;
  });

  async function load(reqOwner: string, reqRepo: string) {
    const isCurrent = latest.begin();
    loading = true;
    error = '';
    try {
      const result = await agentDrafts.list(reqOwner, reqRepo);
      if (isCurrent()) namespaces = result;
    } catch (e) {
      if (isCurrent()) error = toErrorMessage(e, t('agent_drafts.load_failed'));
    } finally {
      if (isCurrent()) loading = false;
    }
  }

  async function createNamespace(event: SubmitEvent) {
    event.preventDefault();
    const value = prefix.trim();
    if (!value.endsWith('/')) {
      createError = t('agent_drafts.prefix_slash');
      return;
    }
    try {
      creating = true;
      createError = '';
      await agentDrafts.create(owner, repo, value, ttlDays * 86_400);
      prefix = 'agent/';
      await load(owner, repo);
    } catch (e) {
      createError = toErrorMessage(e, t('agent_drafts.create_failed'));
    } finally {
      creating = false;
    }
  }

  async function extend(namespace: DraftNamespace) {
    try {
      busyId = namespace.id;
      error = '';
      await agentDrafts.extend(owner, repo, namespace.id, namespace.ttl_secs);
      await load(owner, repo);
    } catch (e) {
      error = toErrorMessage(e, t('agent_drafts.extend_failed'));
    } finally {
      busyId = null;
    }
  }

  async function close(namespace: DraftNamespace) {
    if (
      !(await confirmDialog({
        variant: 'danger',
        message: t('agent_drafts.close_confirm', { prefix: namespace.prefix }),
      }))
    )
      return;
    try {
      busyId = namespace.id;
      error = '';
      await agentDrafts.close(owner, repo, namespace.id);
      await load(owner, repo);
    } catch (e) {
      error = toErrorMessage(e, t('agent_drafts.close_failed'));
    } finally {
      busyId = null;
    }
  }

  function formatDate(value: string) {
    const date = new Date(value);
    return Number.isNaN(date.getTime()) ? value : date.toLocaleString();
  }
</script>

<svelte:head>
  <title>{t('agent_drafts.title')} · {owner}/{repo} · IronForge</title>
</svelte:head>

<div class="drafts-page">
  <header class="page-header">
    <h1>{t('agent_drafts.title')}</h1>
    <p class="subtitle">{t('agent_drafts.subtitle')}</p>
  </header>

  {#if error}
    <ErrorBanner message={error} />
  {/if}

  <section class="settings-section">
    <h2>{t('agent_drafts.create_title')}</h2>
    <p class="field-hint">{t('agent_drafts.create_hint')}</p>
    {#if createError}<ErrorBanner message={createError} />{/if}
    <form class="create-form" onsubmit={createNamespace}>
      <label>
        {t('agent_drafts.prefix_label')}
        <input bind:value={prefix} placeholder="agent/42/" disabled={creating} />
      </label>
      <label>
        {t('agent_drafts.ttl_label')}
        <input type="number" min="1" max="30" bind:value={ttlDays} disabled={creating} />
      </label>
      <button type="submit" class="btn btn-primary" disabled={creating}>
        {creating ? t('agent_drafts.creating') : t('agent_drafts.create')}
      </button>
    </form>
  </section>

  <section class="settings-section">
    <h2>{t('agent_drafts.list_title')}</h2>
    {#if loading}
      <LoadingState />
    {:else if namespaces.length === 0}
      <EmptyState title={t('agent_drafts.empty')} description={t('agent_drafts.empty_hint')} />
    {:else}
      <div class="table-wrap">
        <table>
          <thead>
            <tr>
              <th>{t('agent_drafts.prefix_label')}</th>
              <th>{t('agent_drafts.state_label')}</th>
              <th>{t('agent_drafts.expires_label')}</th>
              <th>{t('agent_drafts.delete_due_label')}</th>
              <th></th>
            </tr>
          </thead>
          <tbody>
            {#each namespaces as namespace (namespace.id)}
              <tr>
                <td><code>{namespace.prefix}</code></td>
                <td><span class="state-pill" class:expiring={namespace.state === 'expiring'}>{namespace.state}</span></td>
                <td>{formatDate(namespace.expires_at)}</td>
                <td>{formatDate(namespace.delete_due_at)}</td>
                <td class="actions">
                  <button
                    type="button"
                    class="btn btn-sm btn-secondary"
                    disabled={busyId === namespace.id || namespace.state === 'deleted'}
                    onclick={() => extend(namespace)}
                  >
                    {t('agent_drafts.extend')}
                  </button>
                  <button
                    type="button"
                    class="btn btn-sm btn-danger"
                    disabled={busyId === namespace.id || namespace.state === 'deleted'}
                    onclick={() => close(namespace)}
                  >
                    {t('agent_drafts.close')}
                  </button>
                </td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
    {/if}
  </section>
</div>

<style>
  .drafts-page {
    max-width: 980px;
  }

  .page-header h1 {
    margin: 0 0 6px;
  }

  .page-header .subtitle {
    margin: 0 0 20px;
    color: var(--text-secondary);
  }

  h2 {
    margin: 0 0 8px;
    font-size: 16px;
  }

  .create-form {
    display: grid;
    grid-template-columns: minmax(180px, 1.4fr) minmax(90px, 0.5fr) auto;
    align-items: end;
    gap: 12px;
    margin-top: 12px;
  }

  .create-form label {
    display: flex;
    flex-direction: column;
    gap: 6px;
    font-size: 13px;
    font-weight: 600;
    color: var(--text-secondary);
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
  }

  th {
    font-size: 12px;
    color: var(--text-secondary);
    text-transform: uppercase;
  }

  .actions {
    display: flex;
    gap: 8px;
    justify-content: flex-end;
  }

  .state-pill {
    padding: 1px 8px;
    border-radius: 999px;
    font-size: 11px;
    background: rgba(63, 185, 80, 0.15);
    color: var(--green);
  }

  .state-pill.expiring {
    background: rgba(210, 153, 34, 0.15);
    color: var(--yellow, #d29922);
  }
</style>