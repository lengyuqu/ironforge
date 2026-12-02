<script lang="ts">
  import { onDestroy } from 'svelte';
  import EmptyState from '$lib/components/EmptyState.svelte';
  import { confirmDialog } from '$lib/components/confirm.svelte';
  import type { Webhook, WebhookClient } from '$lib/api/webhooks';
  import { toast } from '$lib/components/toast.svelte';
  import { toErrorMessage } from '$lib/utils/error';
  import { createT } from '$lib/i18n';

  const t = createT();

  let {
    client,
    historyBase,
    hooks,
    onChanged,
    onEdit,
  }: {
    client: Pick<WebhookClient, 'update' | 'remove'>;
    historyBase?: string;
    hooks: Webhook[];
    onChanged: () => void | Promise<void>;
    onEdit?: (hook: Webhook) => void;
  } = $props();

  let mounted = true;
  onDestroy(() => { mounted = false; });

  let deletingId = $state<number | null>(null);

  async function setActive(hook: Webhook, nextActive: boolean) {
    try {
      await client.update(hook.id, { active: nextActive });
      if (!mounted) return;
      toast.success(t('settings.webhooks.updated', 'Webhook updated.'));
      await onChanged();
    } catch (e) {
      if (mounted) toast.error(toErrorMessage(e, t('settings.webhooks.update_failed', 'Failed to update webhook')));
    }
  }

  async function removeWebhook(hook: Webhook) {
    if (!(await confirmDialog({ variant: 'danger', message: t('settings.webhooks.delete_confirm', `Delete webhook ${hook.url}?`) })) || !mounted) return;

    deletingId = hook.id;
    try {
      await client.remove(hook.id);
      if (!mounted) return;
      toast.success(t('settings.webhooks.deleted', 'Webhook deleted.'));
      await onChanged();
    } catch (e) {
      if (mounted) toast.error(toErrorMessage(e, t('settings.webhooks.delete_failed', 'Failed to delete webhook')));
    } finally {
      deletingId = null;
    }
  }

  function eventList(hook: Webhook) {
    return hook.events.split(',').map((event) => event.trim()).filter(Boolean).join(', ');
  }
</script>

{#if hooks.length === 0}
  <EmptyState title={t('settings.webhooks.empty', 'No webhooks configured yet.')} />
{:else}
  <div class="hook-list">
    {#each hooks as hook (hook.id)}
      <article class="hook-item surface">
        <div class="hook-main">
          <div class="hook-url">{hook.url || t('settings.webhooks.unknown_target')}</div>
          <div class="hook-meta">
            <span>{t(`settings.webhooks.channels.${hook.channel ?? 'ironforge'}`)}</span>
            <span>{hook.content_type}</span>
            <span>{hook.events === '*' ? t('settings.webhooks.all_events') : eventList(hook)}</span>
          </div>
        </div>
        <div class="hook-actions">
          {#if historyBase}
            <a class="btn-outline" href={`${historyBase}/${hook.id}/deliveries`}>
              {t('settings.webhooks.delivery_history')}
            </a>
          {/if}
          {#if onEdit}
            <button class="btn-outline" type="button" onclick={() => onEdit?.(hook)}>{t('common.edit')}</button>
          {/if}
          <label class="checkbox-row compact">
            <input type="checkbox" checked={hook.active} onchange={(e) => setActive(hook, e.currentTarget.checked)} />
            <span>{hook.active ? t('settings.webhooks.enabled', 'Enabled') : t('settings.webhooks.disabled', 'Disabled')}</span>
          </label>
          <button class="btn btn-danger" type="button" onclick={() => removeWebhook(hook)} disabled={deletingId === hook.id}>
            {deletingId === hook.id ? t('common.loading') : t('common.delete')}
          </button>
        </div>
      </article>
    {/each}
  </div>
{/if}

<style>
  .hook-list {
    display: flex;
    flex-direction: column;
    gap: 0.75rem;
  }

  .hook-item {
    display: flex;
    justify-content: space-between;
    gap: 1rem;
    padding: 1rem;
  }

  .hook-main {
    min-width: 0;
  }

  .hook-url {
    overflow-wrap: anywhere;
    color: var(--text-primary);
    font-weight: 600;
  }

  .hook-meta {
    display: flex;
    flex-wrap: wrap;
    gap: 0.75rem;
    margin-top: 0.4rem;
    color: var(--text-secondary);
    font-size: 0.85rem;
  }

  .hook-actions {
    display: flex;
    align-items: center;
    gap: 0.75rem;
    flex-wrap: wrap;
  }

  .checkbox-row.compact {
    display: flex;
    align-items: center;
    gap: 0.5rem;
    white-space: nowrap;
    color: var(--text-primary);
    font-weight: 400;
  }

  @media (max-width: 720px) {
    .hook-item,
    .hook-actions {
      display: flex;
      flex-direction: column;
      align-items: stretch;
    }
  }
</style>
