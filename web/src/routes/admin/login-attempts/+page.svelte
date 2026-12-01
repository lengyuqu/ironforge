<script lang="ts">
  import LoginAttemptsSection from '$lib/components/admin/LoginAttemptsSection.svelte';
  import { createT } from '$lib/i18n';
  import { isAdmin, isAuthReady } from '$lib/stores/auth.svelte';

  const t = createT();
</script>

<svelte:head>
  <title>{t('admin.login_attempts.title')} · {t('admin.title')} · IronForge</title>
</svelte:head>

<h1>{t('admin.login_attempts.title')}</h1>

{#if isAuthReady() && isAdmin()}
  <LoginAttemptsSection />
{/if}

<style>
  h1 { margin: 0 0 16px; }
</style>
