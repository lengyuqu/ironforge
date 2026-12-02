<script lang="ts">
  import { toErrorMessage } from '$lib/utils/error';
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import LoadingState from '$lib/components/LoadingState.svelte';
  import Modal from '$lib/components/Modal.svelte';
  import { onMount, onDestroy } from 'svelte';
  import { createT } from '$lib/i18n';
  import { createLatest } from '$lib/utils/latest';
  import type { Webhook, WebhookClient } from '$lib/api/webhooks';
  import WebhookForm from '$lib/components/settings/WebhookForm.svelte';
  import WebhookList from '$lib/components/settings/WebhookList.svelte';

  const t = createT();
  const latest = createLatest();
  let { client, title, description, historyBase }: {
    client: WebhookClient;
    title: string;
    description: string;
    historyBase?: string;
  } = $props();

  let hooks = $state<Webhook[]>([]);
  let loading = $state(true);
  let error = $state('');
  let loaded = $state(false);
  let editing = $state<Webhook | null>(null);

  let mounted = true;
  onMount(() => { void loadWebhooks(); });
  onDestroy(() => {
    mounted = false;
    latest.invalidate();
  });

  async function loadWebhooks() {
    if (!mounted) return;
    const isCurrent = latest.begin();
    try {
      loading = true;
      error = '';
      const list = await client.list({ signal: isCurrent.signal });
      if (!isCurrent()) return;
      hooks = list;
      loaded = true;
    } catch (err) {
      if (!isCurrent()) return;
      error = toErrorMessage(err, t('settings.webhooks.load_failed', 'Failed to load webhooks'));
    } finally {
      if (isCurrent()) {
        loading = false;
      }
    }
  }
</script>

<div class="webhooks-page">
  <div class="page-header">
    <div>
      <h1>{title}</h1>
      <p>{description}</p>
    </div>
  </div>

  {#if error}
    <ErrorBanner message={error}>
      <button type="button" class="btn-outline btn-sm" onclick={loadWebhooks}>{t('common.retry')}</button>
    </ErrorBanner>
  {:else if !loaded}
    <LoadingState />
  {:else}
    <section class="settings-section">
      <h2>{t('settings.webhooks.create_title', 'Add webhook')}</h2>
      <WebhookForm {client} onCreated={loadWebhooks} />
    </section>

    <section class="settings-section">
      <h2>{t('settings.webhooks.current', 'Configured webhooks')}</h2>
      {#if loading}
        <LoadingState />
      {:else}
        <WebhookList {client} {historyBase} {hooks} onChanged={loadWebhooks} onEdit={(hook) => (editing = hook)} />
      {/if}
    </section>
  {/if}
</div>

{#if editing}
  <Modal open class="modal-wide" title={t('settings.webhooks.edit')} onClose={() => (editing = null)}>
    {#key editing.id}
      <WebhookForm {client} hook={editing} onCancel={() => (editing = null)} onCreated={() => {
        editing = null;
        return loadWebhooks();
      }} />
    {/key}
  </Modal>
{/if}

<style>
  .webhooks-page {
    max-width: 900px;
  }

  h1 {
    margin: 0 0 0.5rem;
    color: var(--text-primary);
  }

  h2 {
    margin: 0 0 1rem;
    color: var(--text-primary);
  }

  p {
    margin: 0;
    color: var(--text-secondary);
    font-size: 0.95rem;
  }

</style>
