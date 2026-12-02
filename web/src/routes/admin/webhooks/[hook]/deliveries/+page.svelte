<script lang="ts">
  import { page } from '$app/state';
  import { createWebhookClient } from '$lib/api/webhooks';
  import WebhookDeliveryHistory from '$lib/components/settings/WebhookDeliveryHistory.svelte';
  import { createT } from '$lib/i18n';

  const t = createT();
  const client = createWebhookClient('/admin/hooks/system');
  const hookId = $derived(Number(page.params.hook));
</script>

<svelte:head><title>{t('settings.webhooks.delivery_history')} · IronForge</title></svelte:head>

{#key hookId}
  <WebhookDeliveryHistory {client} {hookId} backHref="/admin/webhooks" />
{/key}
