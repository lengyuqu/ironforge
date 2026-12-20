<script lang="ts">
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import { agents } from '$lib/api/client.svelte';
  import { toErrorMessage } from '$lib/utils/error';
  import { createT } from '$lib/i18n';

  const t = createT();

  let {
    onCreated,
  }: {
    /** Called after a successful create so the parent can reload the list. */
    onCreated: () => void | Promise<void>;
  } = $props();

  let name = $state('');
  let description = $state('');
  let creating = $state(false);
  let error = $state('');

  async function createAgent(event: SubmitEvent) {
    event.preventDefault();
    if (!name.trim()) {
      error = t('settings.agents.name_required');
      return;
    }
    try {
      creating = true;
      error = '';
      await agents.create(name.trim(), description.trim() || undefined);
      name = '';
      description = '';
      await onCreated();
    } catch (err) {
      error = toErrorMessage(err, t('settings.agents.create_failed'));
    } finally {
      creating = false;
    }
  }
</script>

<section class="settings-section">
  <h2>{t('settings.agents.create_title')}</h2>

  {#if error}
    <ErrorBanner message={error} />
  {/if}

  <form class="create-form" onsubmit={createAgent}>
    <label>
      {t('settings.agents.name_label')}
      <input bind:value={name} placeholder="reviewer" maxlength="20" disabled={creating} />
    </label>
    <label>
      {t('settings.agents.description_label')}
      <input
        bind:value={description}
        placeholder={t('settings.agents.description_hint')}
        maxlength="500"
        disabled={creating}
      />
    </label>
    <button type="submit" class="btn btn-primary" disabled={creating || !name.trim()}>
      {creating ? t('settings.agents.creating') : t('settings.agents.create')}
    </button>
  </form>

  <p class="field-hint">{t('settings.agents.name_hint')}</p>
</section>

<style>
  h2 {
    margin: 0 0 16px;
  }

  .create-form {
    display: grid;
    grid-template-columns: minmax(150px, 0.6fr) minmax(220px, 1.4fr) auto;
    align-items: end;
    gap: 12px;
  }

  label {
    display: flex;
    flex-direction: column;
    gap: 6px;
    color: var(--text-secondary);
    font-size: 13px;
    font-weight: 600;
  }

  input {
    min-height: 36px;
  }

  @media (max-width: 720px) {
    .create-form {
      grid-template-columns: 1fr;
    }
  }
</style>