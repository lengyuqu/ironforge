<script lang="ts">
  // Linked SSO accounts: which identity providers can sign in as this user, and
  // the way to unlink one. The server refuses to remove the last sign-in method
  // of an account without a local password, so the error text matters here.
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import EmptyState from '$lib/components/EmptyState.svelte';
  import LoadingState from '$lib/components/LoadingState.svelte';
  import { confirmDialog } from '$lib/components/confirm.svelte';
  import { auth, type LinkedSsoAccount } from '$lib/api/auth';
  import { toErrorMessage } from '$lib/utils/error';
  import { createT } from '$lib/i18n';

  const t = createT();

  let accounts = $state<LinkedSsoAccount[]>([]);
  let loading = $state(true);
  let error = $state('');
  let unlinking = $state<string | null>(null);
  let refreshing = $state<string | null>(null);
  let notice = $state('');

  $effect(() => {
    void load();
  });

  async function load() {
    try {
      loading = true;
      error = '';
      accounts = await auth.listLinkedAccounts();
    } catch (e) {
      error = toErrorMessage(e, t('settings.sso.load_failed'));
      accounts = [];
    } finally {
      loading = false;
    }
  }

  async function unlink(account: LinkedSsoAccount) {
    if (
      !(await confirmDialog({
        variant: 'danger',
        message: t('settings.sso.unlink_confirm', { name: account.name }),
      }))
    )
      return;
    try {
      unlinking = account.slug;
      error = '';
      await auth.unlinkAccount(account.slug);
      await load();
    } catch (e) {
      error = toErrorMessage(e, t('settings.sso.unlink_failed'));
    } finally {
      unlinking = null;
    }
  }

  /** Renew the provider's stored tokens. The new token is never rendered: it
   * is a credential, and the page only needs to know the call succeeded. */
  async function refresh(account: LinkedSsoAccount) {
    try {
      refreshing = account.slug;
      error = '';
      notice = '';
      await auth.refreshAccount(account.slug);
      notice = t('settings.sso.refreshed', { name: account.name });
      await load();
    } catch (e) {
      error = toErrorMessage(e, t('settings.sso.refresh_failed'));
    } finally {
      refreshing = null;
    }
  }

  function formatDate(value: string) {
    const date = new Date(value);
    return Number.isNaN(date.getTime()) ? value : date.toLocaleDateString();
  }
</script>

<section class="settings-section">
  <h2>{t('settings.sso.title')}</h2>
  <p class="field-hint">{t('settings.sso.description')}</p>

  {#if error}
    <ErrorBanner message={error} />
  {/if}
  {#if notice}<p class="notice">{notice}</p>{/if}

  {#if loading}
    <LoadingState compact />
  {:else if accounts.length === 0}
    <EmptyState title={t('settings.sso.empty')} description={t('settings.sso.empty_hint')} />
  {:else}
    <ul class="account-list">
      {#each accounts as account (account.slug)}
        <li class="account surface">
          <div class="account-body">
            <strong>{account.name}</strong>
            <span class="account-meta">{account.provider_username} · {account.email}</span>
            <span class="account-meta">{t('settings.sso.linked_at', { date: formatDate(account.linked_at) })}</span>
          </div>
          <div class="account-actions">
            <button
              type="button"
              class="btn btn-sm btn-secondary"
              disabled={refreshing === account.slug}
              onclick={() => refresh(account)}
            >
              {refreshing === account.slug ? t('settings.sso.refreshing') : t('settings.sso.refresh')}
            </button>
            <button
              type="button"
              class="btn btn-sm btn-danger"
              disabled={unlinking === account.slug}
              onclick={() => unlink(account)}
            >
              {unlinking === account.slug ? t('settings.sso.unlinking') : t('settings.sso.unlink')}
            </button>
          </div>
        </li>
      {/each}
    </ul>
  {/if}
</section>

<style>
  h2 {
    margin: 0 0 8px;
  }

  .account-list {
    display: flex;
    flex-direction: column;
    gap: 10px;
    margin: 16px 0 0;
    padding: 0;
    list-style: none;
  }

  .account {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 16px;
    padding: 12px 16px;
  }

  .account-body {
    display: flex;
    flex-direction: column;
    gap: 2px;
    min-width: 0;
  }

  .account-meta {
    color: var(--text-secondary);
    font-size: 12px;
    overflow-wrap: anywhere;
  }

  .account-actions {
    display: flex;
    gap: 8px;
    flex-shrink: 0;
  }

  .notice {
    margin: 0 0 12px;
    color: var(--green);
    font-size: 13px;
  }
</style>
