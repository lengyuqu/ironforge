<script lang="ts">
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import LoadingState from '$lib/components/LoadingState.svelte';
  import EmptyState from '$lib/components/EmptyState.svelte';
  import Modal from '$lib/components/Modal.svelte';
  import { confirmDialog } from '$lib/components/confirm.svelte';
  import { agents, type AccessToken, type AgentInfo, type CreatedToken } from '$lib/api/client.svelte';
  import { toErrorMessage } from '$lib/utils/error';
  import { createT } from '$lib/i18n';

  const t = createT();

  let {
    agent,
    onClose,
  }: {
    agent: AgentInfo;
    onClose: () => void;
  } = $props();

  let tokenList = $state<AccessToken[]>([]);
  let loading = $state(true);
  let error = $state('');
  let name = $state('');
  let scopes = $state('repo');
  let repos = $state('');
  let refs = $state('');
  let expiresAt = $state('');
  let creating = $state(false);
  let revokingId = $state<number | null>(null);
  let created = $state<CreatedToken | null>(null);
  let copied = $state(false);

  $effect(() => {
    void loadTokens();
  });

  async function loadTokens() {
    try {
      loading = true;
      error = '';
      tokenList = await agents.listTokens(agent.username);
    } catch (err) {
      error = toErrorMessage(err, t('settings.agents.load_failed'));
    } finally {
      loading = false;
    }
  }

  function splitList(value: string): string[] {
    return value
      .split(/[\s,]+/)
      .map((entry) => entry.trim())
      .filter(Boolean);
  }

  function expiresAtIso(): string | undefined {
    if (!expiresAt) return undefined;
    const parsed = new Date(`${expiresAt}T23:59:59`);
    return Number.isNaN(parsed.getTime()) ? undefined : parsed.toISOString();
  }

  async function issueToken(event: SubmitEvent) {
    event.preventDefault();
    if (!name.trim()) {
      error = t('settings.agents.token_name_required');
      return;
    }
    try {
      creating = true;
      error = '';
      copied = false;
      created = await agents.createToken(agent.username, name.trim(), {
        scopes: scopes.trim() || 'repo',
        expires_at: expiresAtIso(),
        repos: splitList(repos),
        refs: splitList(refs),
      });
      name = '';
      repos = '';
      refs = '';
      expiresAt = '';
      await loadTokens();
    } catch (err) {
      error = toErrorMessage(err, t('settings.agents.token_create_failed'));
    } finally {
      creating = false;
    }
  }

  async function revokeToken(token: AccessToken) {
    if (
      !(await confirmDialog({
        variant: 'danger',
        message: t('settings.agents.token_revoke_confirm', { name: token.name }),
      }))
    )
      return;
    try {
      revokingId = token.id;
      error = '';
      await agents.deleteToken(agent.username, token.id);
      await loadTokens();
    } catch (err) {
      error = toErrorMessage(err, t('settings.agents.token_revoke_failed'));
    } finally {
      revokingId = null;
    }
  }

  async function copyToken() {
    if (!created) return;
    await navigator.clipboard.writeText(created.token);
    copied = true;
  }

  function formatDate(value?: string | null) {
    if (!value) return t('common.never');
    const date = new Date(value);
    return Number.isNaN(date.getTime()) ? value : date.toLocaleDateString();
  }
</script>

<Modal open class="modal-wide" title={t('settings.agents.tokens_title', { name: agent.username })} onClose={onClose}>
  {#if error}
    <ErrorBanner message={error} />
  {/if}

  <p class="field-hint">{t('settings.agents.tokens_hint')}</p>

  {#if created}
    <div class="token-created surface">
      <div>
        <strong>{t('settings.agents.token_created_title')}</strong>
        <p>{t('settings.agents.token_created_hint')}</p>
      </div>
      <code>{created.token}</code>
      <button type="button" class="btn btn-primary" onclick={copyToken}>
        {copied ? t('common.copied') : t('common.copy')}
      </button>
    </div>
  {/if}

  <form class="token-form" onsubmit={issueToken}>
    <label>
      {t('settings.agents.token_name_label')}
      <input bind:value={name} placeholder="ci" disabled={creating} />
    </label>
    <label>
      {t('settings.agents.token_scopes_label')}
      <input bind:value={scopes} placeholder="repo" disabled={creating} />
    </label>
    <label>
      {t('settings.agents.token_repos_label')}
      <input bind:value={repos} placeholder="owner/name" disabled={creating} />
    </label>
    <label>
      {t('settings.agents.token_refs_label')}
      <input bind:value={refs} placeholder="agent/*" disabled={creating} />
    </label>
    <label>
      {t('settings.agents.token_expires_label')}
      <input type="date" bind:value={expiresAt} disabled={creating} />
    </label>
    <button type="submit" class="btn btn-primary" disabled={creating || !name.trim()}>
      {creating ? t('settings.agents.token_creating') : t('settings.agents.token_create')}
    </button>
  </form>

  {#if loading}
    <LoadingState compact />
  {:else if tokenList.length === 0}
    <EmptyState title={t('settings.agents.token_empty')} />
  {:else}
    <div class="table-wrap">
      <table>
        <thead>
          <tr>
            <th>{t('settings.agents.token_name_label')}</th>
            <th>{t('settings.agents.token_scopes_label')}</th>
            <th>{t('settings.agents.token_created_label')}</th>
            <th>{t('settings.agents.token_last_used_label')}</th>
            <th>{t('settings.agents.token_expires_label')}</th>
            <th></th>
          </tr>
        </thead>
        <tbody>
          {#each tokenList as token (token.id)}
            <tr>
              <td>{token.name}</td>
              <td>
                <code>{token.scopes}</code>
                {#if token.repos && token.repos.length}
                  <div class="token-limits">{token.repos.join(', ')}</div>
                {/if}
                {#if token.refs && token.refs.length}
                  <div class="token-limits">{token.refs.join(', ')}</div>
                {/if}
              </td>
              <td>{formatDate(token.created_at)}</td>
              <td>{formatDate(token.last_used_at)}</td>
              <td>{formatDate(token.expires_at)}</td>
              <td class="actions">
                <button
                  type="button"
                  class="btn btn-sm btn-danger"
                  disabled={revokingId === token.id}
                  onclick={() => revokeToken(token)}
                >
                  {revokingId === token.id
                    ? t('settings.agents.token_revoking')
                    : t('settings.agents.token_revoke')}
                </button>
              </td>
            </tr>
          {/each}
        </tbody>
      </table>
    </div>
  {/if}
</Modal>

<style>
  .token-form {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(150px, 1fr));
    align-items: end;
    gap: 12px;
    margin: 16px 0 24px;
  }

  label {
    display: flex;
    flex-direction: column;
    gap: 6px;
    color: var(--text-secondary);
    font-size: 13px;
    font-weight: 600;
  }

  .token-created {
    display: grid;
    grid-template-columns: minmax(0, 1fr) auto;
    gap: 12px;
    align-items: center;
    padding: 14px 16px;
    margin-bottom: 16px;
  }

  .token-created code {
    grid-column: 1 / -1;
    display: block;
    padding: 10px;
    overflow-x: auto;
    background: var(--bg-primary);
    border: 1px solid var(--border);
    border-radius: var(--radius);
  }

  .token-created p {
    margin: 0;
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
    padding: 8px 10px;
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

  .actions {
    text-align: right;
  }

  .token-limits {
    margin-top: 2px;
    font-size: 12px;
    color: var(--text-secondary);
    overflow-wrap: anywhere;
  }
</style>