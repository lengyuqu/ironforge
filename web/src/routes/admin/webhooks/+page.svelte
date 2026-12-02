<script lang="ts">
  import { page } from '$app/state';
  import { createWebhookClient } from '$lib/api/webhooks';
  import WebhookSettings from '$lib/components/settings/WebhookSettings.svelte';
  import { createT } from '$lib/i18n';

  const t = createT();
  const kind = $derived(page.url.searchParams.get('scope') === 'default' ? 'default' : 'system');
  const client = $derived(createWebhookClient(`/admin/hooks/${kind}`));
  const title = $derived(t(`settings.webhooks.${kind}_title`));
  const description = $derived(t(`settings.webhooks.${kind}_desc`));
</script>

<svelte:head><title>{title} · IronForge</title></svelte:head>

<nav aria-label={t('settings.webhooks.title')}>
  <a class="btn-outline btn-sm" href="/admin/webhooks" aria-current={kind === 'system' ? 'page' : undefined}>
    {t('settings.webhooks.system_title')}
  </a>
  <a class="btn-outline btn-sm" href="/admin/webhooks?scope=default" aria-current={kind === 'default' ? 'page' : undefined}>
    {t('settings.webhooks.default_title')}
  </a>
</nav>
{#key kind}
  <WebhookSettings {client} {title} {description} historyBase={kind === 'system' ? '/admin/webhooks' : undefined} />
{/key}

<style>
  nav { display: flex; gap: 8px; flex-wrap: wrap; margin-bottom: 16px; }
  [aria-current='page'] { color: var(--accent); border-color: var(--accent); }
</style>
