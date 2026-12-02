<script lang="ts">
  import { page } from '$app/state';
  import { createWebhookClient } from '$lib/api/webhooks';
  import WebhookDeliveryHistory from '$lib/components/settings/WebhookDeliveryHistory.svelte';
  import { createT } from '$lib/i18n';

  const t = createT();
  const name = $derived(encodeURIComponent(page.params.name!));
  const client = $derived(createWebhookClient(`/orgs/${name}/hooks`));
  const backHref = $derived(`/orgs/${name}/webhooks`);
  const hookId = $derived(Number(page.params.hook));
</script>

<svelte:head>
  <title>{t('settings.webhooks.delivery_history')} · {page.params.name} · IronForge</title>
</svelte:head>

<div class="page-container">
  {#key `${name}/${hookId}`}
    <WebhookDeliveryHistory {client} {backHref} {hookId} />
  {/key}
</div>
