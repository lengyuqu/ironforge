<script lang="ts" module>
  export interface GrantReviewBounds {
    permission: 'none' | 'read' | 'write';
    repositories: { id: number; full_name: string }[];
    expires_at: string;
  }
</script>

<script lang="ts">
  import { createT, locale } from '$lib/i18n';

  interface Props {
    organization: string;
    subject: string;
    client: string;
    current: GrantReviewBounds | null;
    requested: GrantReviewBounds;
    requestExpiresAt: string;
    busy?: boolean;
    onDecide: (approve: boolean) => void;
  }

  let { organization, subject, client, current, requested, requestExpiresAt, busy = false, onDecide }: Props = $props();
  const t = createT();

  function localTime(value: string) {
    const date = new Date(value);
    if (!Number.isFinite(date.getTime())) return value;
    return date.toLocaleString(locale.value, {
      year: 'numeric', month: 'short', day: 'numeric',
      hour: '2-digit', minute: '2-digit', second: '2-digit', timeZoneName: 'short',
    });
  }

  function permissionLabel(permission: GrantReviewBounds['permission']) {
    switch (permission) {
      case 'none': return t('settings.org_grants.no_access');
      case 'read': return t('settings.org_grants.read');
      case 'write': return t('settings.org_grants.write');
    }
  }
</script>

<dl class="request-details">
  <dt>{t('settings.org_grants.organization')}</dt>
  <dd>{organization}</dd>
  <dt>{t('settings.org_grants.account')}</dt>
  <dd>@{subject}</dd>
  <dt>{t('settings.org_grants.client')}</dt>
  <dd>{client}</dd>
  <dt>{t('settings.org_grants.review_deadline')}</dt>
  <dd><time datetime={requestExpiresAt} title={requestExpiresAt}>{localTime(requestExpiresAt)}</time></dd>
</dl>

{#snippet bounds(scope: GrantReviewBounds)}
  <dl>
    <dt>{t('settings.org_grants.permission')}</dt>
    <dd>{permissionLabel(scope.permission)}</dd>
    <dt>{t('settings.org_grants.repositories')}</dt>
    <dd>
      {#if scope.repositories.length}
        <ul>
          {#each scope.repositories as repo (repo.id)}
            <li>{repo.full_name}</li>
          {/each}
        </ul>
      {:else}
        {t('settings.org_grants.no_repositories')}
      {/if}
    </dd>
    <dt>{t('settings.org_grants.expires_at')}</dt>
    <dd><time datetime={scope.expires_at} title={scope.expires_at}>{localTime(scope.expires_at)}</time></dd>
  </dl>
{/snippet}

<div class="bounds">
  <section aria-label={t('settings.org_grants.current')}>
    <h2>{t('settings.org_grants.current')}</h2>
    {#if current}
      {@render bounds(current)}
    {:else}
      <p>{t('settings.org_grants.no_current')}</p>
    {/if}
  </section>
  <section aria-label={t('settings.org_grants.requested')}>
    <h2>{t('settings.org_grants.requested')}</h2>
    {@render bounds(requested)}
  </section>
</div>

<div class="actions">
  <button type="button" class="btn" disabled={busy} onclick={() => onDecide(false)}>
    {t('settings.org_grants.deny')}
  </button>
  <button type="button" class="btn btn-primary" disabled={busy} onclick={() => onDecide(true)}>
    {t('settings.org_grants.approve')}
  </button>
</div>

<style>
  dl { margin: 0; overflow-wrap: anywhere; }
  dt { font-weight: 600; }
  dd { margin: 0 0 .75rem; }
  ul { margin: 0; padding-left: 1.25rem; }
  h2 { font-size: 1rem; margin: 0 0 .75rem; }
  .bounds { display: grid; grid-template-columns: repeat(auto-fit, minmax(min(100%, 14rem), 1fr)); gap: 1.5rem; }
  .actions { display: flex; flex-wrap: wrap; gap: .75rem; margin-top: 1rem; }
</style>
