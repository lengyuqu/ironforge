<script lang="ts">
  import { page } from '$app/state';
  import { createWebhookClient } from '$lib/api/webhooks';
  import WebhookSettings from '$lib/components/settings/WebhookSettings.svelte';
  import { createT } from '$lib/i18n';

  const t = createT();
  const name = $derived(encodeURIComponent(page.params.name!));
  const client = $derived(createWebhookClient(`/orgs/${name}/hooks`));
  const historyBase = $derived(`/orgs/${name}/webhooks`);
</script>

<svelte:head>
  <title>{t('settings.webhooks.organization_title')} · {page.params.name} · IronForge</title>
</svelte:head>

<div class="page-container">
  <a class="back-link" href={`/orgs/${name}`}>{page.params.name}</a>
  {#key name}
    <WebhookSettings {client} {historyBase} title={t('settings.webhooks.organization_title')}
      description={t('settings.webhooks.organization_desc')} />
  {/key}
</div>

<style>
  .back-link { display: inline-block; margin-bottom: 12px; }
</style>
