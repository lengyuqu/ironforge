<script lang="ts">
  import { page } from '$app/state';
  import { createWebhookClient } from '$lib/api/webhooks';
  import WebhookSettings from '$lib/components/settings/WebhookSettings.svelte';
  import { createT } from '$lib/i18n';

  const t = createT();
  const owner = $derived(encodeURIComponent(page.params.owner!));
  const repo = $derived(encodeURIComponent(page.params.repo!));
  const client = $derived(createWebhookClient(`/repos/${owner}/${repo}/hooks`));
  const historyBase = $derived(`/${owner}/${repo}/settings/webhooks`);
</script>

<svelte:head>
  <title>{t('settings.webhooks.title')} · {page.params.owner}/{page.params.repo} · IronForge</title>
</svelte:head>

{#key historyBase}
  <WebhookSettings {client} {historyBase} title={t('settings.webhooks.title')} description={t('settings.webhooks.desc')} />
{/key}
