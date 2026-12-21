<script lang="ts">
  import { request } from '$lib/api/_base.svelte';
  import { getUser } from '$lib/stores/auth.svelte';
  import { createT } from '$lib/i18n';
  import { toErrorMessage } from '$lib/utils/error';
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';

  const t = createT();
  let code = $state('');
  let busy = $state(false);
  let decision = $state<boolean | null>(null);
  let error = $state('');
  const valid = $derived(/^[A-HJ-NP-Z2-9]{4}-?[A-HJ-NP-Z2-9]{4}$/i.test(code.trim()));

  async function decide(approve: boolean) {
    if (busy || !valid || decision !== null) return;
    busy = true;
    error = '';
    try {
      await request('/oauth/device/confirm', {
        method: 'POST',
        body: JSON.stringify({ user_code: code.trim(), approve }),
      });
      decision = approve;
      code = '';
    } catch (err) {
      error = toErrorMessage(err, t('common.unknown_error'));
    } finally {
      busy = false;
    }
  }
</script>

<svelte:head><title>{t('settings.device.title')} · IronForge</title></svelte:head>

{#if getUser()}
  <section>
    <h1>{t('settings.device.title')}</h1>
    <p><strong>@{getUser()?.username}</strong></p>
    {#if decision === null}
      <p>{t('settings.device.permissions')}</p>
      <p><strong>{t('settings.device.warning')}</strong></p>
      {#if error}<ErrorBanner message={error} />{/if}
      <label>{t('settings.device.code')}
        <input bind:value={code} disabled={busy} autocomplete="off" autocapitalize="characters"
          spellcheck="false" maxlength="9" placeholder="XXXX-XXXX" />
      </label>
      <div>
        <button class="btn btn-primary" disabled={busy || !valid} onclick={() => decide(true)}>{t('settings.device.allow')}</button>
        <button class="btn" disabled={busy || !valid} onclick={() => decide(false)}>{t('settings.device.deny')}</button>
      </div>
    {:else}
      <p role="status">{decision ? t('settings.device.accepted') : t('settings.device.denied')}</p>
    {/if}
    <a href="/settings/tokens">{t('nav.access_tokens')}</a>
  </section>
{/if}

<style>
  section { max-width: 35rem; line-height: 1.6; }
  p, div { margin: 1rem 0; }
  input { display: block; font: 1.25rem monospace; letter-spacing: .1em; margin-top: .4rem; width: 14rem; padding: .6rem; text-transform: uppercase; }
  div { display: flex; gap: .75rem; }
</style>
