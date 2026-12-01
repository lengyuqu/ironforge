<script lang="ts">
  import { page } from '$app/state';
  import { webhooks, type RepositoryWebhook, type WebhookDelivery } from '$lib/api/webhooks';
  import { confirmDialog } from '$lib/components/confirm.svelte';
  import EmptyState from '$lib/components/EmptyState.svelte';
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import LoadingState from '$lib/components/LoadingState.svelte';
  import SuccessBanner from '$lib/components/SuccessBanner.svelte';
  import { createT, formatDateTime } from '$lib/i18n';
  import { toErrorMessage } from '$lib/utils/error';
  import { createLatest } from '$lib/utils/latest';

  const t = createT();
  const latest = createLatest();
  const owner = $derived(page.params.owner!);
  const repo = $derived(page.params.repo!);
  const hookId = $derived(Number(page.params.hook));
  let hook = $state<RepositoryWebhook | null>(null);
  let deliveries = $state<WebhookDelivery[]>([]);
  let loading = $state(true);
  let loadError = $state('');
  let resendError = $state('');
  let replayed = $state(false);
  let pendingId = $state<number | null>(null);
  let scopeVersion = 0;

  $effect(() => {
    hook = null;
    deliveries = [];
    resendError = '';
    replayed = false;
    pendingId = null;
    void load(owner, repo, hookId);
    return () => {
      scopeVersion += 1;
      latest.invalidate();
    };
  });

  async function load(reqOwner: string, reqRepo: string, reqId: number) {
    if (!Number.isSafeInteger(reqId) || reqId < 1) {
      loadError = t('settings.webhooks.invalid_hook');
      loading = false;
      return;
    }

    const isCurrent = latest.begin();
    loading = true;
    loadError = '';
    try {
      const options = { signal: isCurrent.signal };
      const [currentHook, records] = await Promise.all([
        webhooks.get(reqOwner, reqRepo, reqId, options),
        webhooks.deliveries(reqOwner, reqRepo, reqId, options),
      ]);
      if (!isCurrent()) return;
      hook = currentHook;
      deliveries = records;
    } catch (e) {
      if (isCurrent()) loadError = toErrorMessage(e, t('errors.load_failed'));
    } finally {
      if (isCurrent()) loading = false;
    }
  }

  async function resend(delivery: WebhookDelivery) {
    if (!hook?.active || !delivery.request_payload || pendingId !== null) return;
    const reqOwner = owner;
    const reqRepo = repo;
    const reqId = hookId;
    const version = scopeVersion;
    pendingId = delivery.id;
    resendError = '';
    replayed = false;
    try {
      const confirmed = await confirmDialog({
        title: t('settings.webhooks.resend'),
        message: t('settings.webhooks.resend_confirm', { event: delivery.event, target: hook.url }),
        confirmLabel: t('settings.webhooks.resend'),
      });
      if (!confirmed || version !== scopeVersion) return;
      await webhooks.redeliver(reqOwner, reqRepo, reqId, delivery.id);
      if (version !== scopeVersion) return;
      replayed = true;
      await load(reqOwner, reqRepo, reqId);
    } catch (e) {
      if (version === scopeVersion) resendError = toErrorMessage(e, t('settings.webhooks.resend_failed'));
    } finally {
      if (version === scopeVersion) pendingId = null;
    }
  }
</script>

<svelte:head>
  <title>{t('settings.webhooks.delivery_history')} · {owner}/{repo} · IronForge</title>
</svelte:head>

<a href={`/${owner}/${repo}/settings/webhooks`}>{t('settings.webhooks.back_to_hooks')}</a>
<div class="delivery-header">
  <div>
    <h1>{t('settings.webhooks.delivery_history')}</h1>
    {#if hook}<p class="muted">{hook.url}</p>{/if}
  </div>
  <button type="button" class="btn-outline" disabled={loading || pendingId !== null} onclick={() => load(owner, repo, hookId)}>
    {t('settings.webhooks.refresh_deliveries')}
  </button>
</div>

{#if loadError}<ErrorBanner message={loadError} />{/if}
{#if resendError}<ErrorBanner message={resendError} />{/if}
{#if replayed}<SuccessBanner message={t('settings.webhooks.resend_queued')} />{/if}
{#if hook && !hook.active}<p class="muted inactive">{t('settings.webhooks.resend_inactive')}</p>{/if}

{#if loading && !hook}
  <LoadingState />
{:else if !loadError && !deliveries.length}
  <EmptyState title={t('settings.webhooks.no_deliveries')} />
{:else}
  <div class="deliveries">
    {#each deliveries as delivery (delivery.id)}
      {@const rejected = delivery.response_body?.startsWith('receiver rejected the event')}
      <article class="gh-card delivery">
        <div class="record-header">
          <div class="record-meta">
            <strong>{delivery.event}</strong>
            {#if delivery.response_status != null}
              <span class:success={!rejected && delivery.response_status >= 200 && delivery.response_status < 300} class:failure={rejected || delivery.response_status >= 300}>
                HTTP {delivery.response_status}
              </span>
            {:else}
              <span>{t('settings.webhooks.no_response')}</span>
            {/if}
            {#if rejected}<span class="failure">{t('settings.webhooks.receiver_rejected')}</span>{/if}
            <time datetime={delivery.created_at}>{formatDateTime(delivery.created_at)}</time>
            {#if delivery.duration_ms != null}<span>{t('settings.webhooks.duration', { duration: delivery.duration_ms })}</span>{/if}
          </div>
          <button class="btn-outline btn-sm" type="button" disabled={pendingId !== null || !hook?.active || !delivery.request_payload} onclick={() => resend(delivery)}>
            {pendingId === delivery.id ? t('common.loading') : t('settings.webhooks.resend')}
          </button>
        </div>
        <details>
          <summary>{t('settings.webhooks.delivery_details')}</summary>
          <p class="muted">{t('settings.webhooks.delivery_id', { id: delivery.delivery_id })}</p>
          <h2>{t('settings.webhooks.source_event')}</h2>
          <pre>{delivery.request_payload || t('settings.webhooks.no_body')}</pre>
          <h2>{t('settings.webhooks.response_body')}</h2>
          <pre>{delivery.response_body || t('settings.webhooks.no_body')}</pre>
        </details>
      </article>
    {/each}
  </div>
{/if}

<style>
  .delivery-header, .record-header, .record-meta { display: flex; align-items: center; flex-wrap: wrap; gap: 12px; }
  .delivery-header, .record-header { justify-content: space-between; }
  .delivery-header { margin: 12px 0 20px; overflow-wrap: anywhere; }
  h1, p { margin: 0; }
  h2 { font-size: 14px; }
  .muted, .record-meta { color: var(--text-secondary); font-size: 13px; }
  .inactive { margin-bottom: 12px; }
  .record-meta strong { color: var(--text-primary); }
  .success { color: var(--green); }
  .failure { color: var(--red); }
  .deliveries { display: grid; gap: 10px; }
  .delivery { min-width: 0; padding: 12px 16px; }
  details { margin-top: 8px; }
  summary { cursor: pointer; color: var(--accent); }
  details p { margin-top: 8px; overflow-wrap: anywhere; }
  pre { overflow: auto; max-height: 18rem; padding: 10px; margin: 0; background: var(--bg-secondary); }
</style>
