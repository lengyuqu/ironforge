<script lang="ts">
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import LoadingState from '$lib/components/LoadingState.svelte';
  import { setBanner, clearBanner } from '$lib/stores/instance.svelte';
  import { isAuthReady, isAdmin } from '$lib/stores/auth.svelte';
  import { admin } from '$lib/api/client.svelte';
  import { toErrorMessage } from '$lib/utils/error';
  import { createLatest } from '$lib/utils/latest';
  import InstanceSettingsSection from '$lib/components/admin/InstanceSettingsSection.svelte';
  import { createT } from '$lib/i18n';

  const t = createT();
  const latest = createLatest();

  let loading = $state(true);
  let error = $state('');
  let settings = $state<Awaited<ReturnType<typeof admin.getSettings>> | null>(null);
  $effect(() => {
    if (!isAuthReady() || !isAdmin()) return;
    void loadSettings();
    return () => latest.invalidate();
  });

  async function loadSettings() {
    const isCurrent = latest.begin();
    try {
      loading = true;
      error = '';
      const data = await admin.getSettings({ signal: isCurrent.signal });
      if (!isCurrent()) return;
      settings = data;

      if (data.banner_message) {
        setBanner(data.banner_message, data.banner_type);
      } else {
        clearBanner();
      }
    } catch (e: unknown) {
      if (!isCurrent()) return;
      error = toErrorMessage(e, t('errors.load_failed'));
    } finally {
      if (isCurrent()) {
        loading = false;
      }
    }
  }
</script>

<svelte:head>
  <title>{t('admin.instance.page_title')}</title>
</svelte:head>

<div class="settings-page">
  <h1>{t('admin.instance.title')}</h1>

  <div class="security-links">
    <a href="/admin/auth">{t('admin.sso.title')}</a>
    <a href="/admin/login-attempts">{t('admin.login_attempts.title')}</a>
  </div>

  {#if error}
    <ErrorBanner message={error}>
      <button class="btn-outline btn-sm" type="button" onclick={loadSettings}>{t('common.retry')}</button>
    </ErrorBanner>
  {:else if loading}
    <LoadingState />
  {:else if settings}
    <InstanceSettingsSection
      initialMaintenanceMode={settings.maintenance_mode}
      initialBannerMessage={settings.banner_message || ''}
      initialBannerType={settings.banner_type || 'info'}
    />
  {/if}
</div>

<style>
  .settings-page { max-width: 780px; }
  h1 { margin-bottom: 12px; }
  .security-links { display: flex; flex-wrap: wrap; gap: 8px 16px; margin-bottom: 24px; }
</style>
