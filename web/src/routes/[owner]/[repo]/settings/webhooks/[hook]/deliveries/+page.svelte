<script lang="ts">
  import { page } from '$app/state';
  import { createWebhookClient } from '$lib/api/webhooks';
  import WebhookDeliveryHistory from '$lib/components/settings/WebhookDeliveryHistory.svelte';
  import { createT } from '$lib/i18n';

  const t = createT();
  const owner = $derived(encodeURIComponent(page.params.owner!));
  const repo = $derived(encodeURIComponent(page.params.repo!));
  const hookId = $derived(Number(page.params.hook));
  const client = $derived(createWebhookClient(`/repos/${owner}/${repo}/hooks`));
  const backHref = $derived(`/${owner}/${repo}/settings/webhooks`);
</script>

<svelte:head>
  <title>{t('settings.webhooks.delivery_history')} · {page.params.owner}/{page.params.repo} · IronForge</title>
</svelte:head>

{#key `${backHref}/${hookId}`}
  <WebhookDeliveryHistory {client} {backHref} {hookId} />
{/key}
