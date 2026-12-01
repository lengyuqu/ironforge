<script lang="ts">
  import { admin, type AdminSsoProvider } from '$lib/api/client.svelte';
  import SsoProviderSection from '$lib/components/admin/SsoProviderSection.svelte';
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import LoadingState from '$lib/components/LoadingState.svelte';
  import { createT } from '$lib/i18n';
  import { isAdmin, isAuthReady } from '$lib/stores/auth.svelte';
  import { toErrorMessage } from '$lib/utils/error';
  import { createLatest } from '$lib/utils/latest';

  const t = createT();
  const latest = createLatest();

  let providers = $state<AdminSsoProvider[] | null>(null);
  let loading = $state(true);
  let error = $state('');

  $effect(() => {
    if (!isAuthReady() || !isAdmin()) return;
    void loadProviders();
    return () => latest.invalidate();
  });

  async function loadProviders() {
    const isCurrent = latest.begin();
    loading = true;
    error = '';
    try {
      const result = await admin.listSsoProviders({ signal: isCurrent.signal });
      if (isCurrent()) providers = result;
    } catch (e) {
      if (isCurrent()) error = toErrorMessage(e, t('errors.load_failed'));
    } finally {
      if (isCurrent()) loading = false;
    }
  }
</script>

<svelte:head>
  <title>{t('admin.sso.title')} · {t('admin.title')} · IronForge</title>
</svelte:head>

<h1>{t('admin.sso.title')}</h1>

{#if error}
  <ErrorBanner message={error}>
    <button class="btn-outline btn-sm" type="button" onclick={loadProviders}>{t('common.retry')}</button>
  </ErrorBanner>
{:else if loading}
  <LoadingState />
{:else if providers}
  <SsoProviderSection initialProviders={providers} />
{/if}

<style>
  h1 { margin: 0 0 16px; }
</style>
