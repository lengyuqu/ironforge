<script lang="ts">
  import FormField from '$lib/components/FormField.svelte';
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import { timeTracking } from '$lib/api/client.svelte';
  import { toErrorMessage } from '$lib/utils/error';
  import { createT } from '$lib/i18n';

  const t = createT();

  let {
    owner,
    repo,
    issueNumber,
    onAdded,
  }: {
    owner: string;
    repo: string;
    issueNumber: number;
    onAdded: () => void | Promise<void>;
  } = $props();

  let durationHours = $state<number>(1);
  let description = $state('');
  let saving = $state(false);
  let error = $state('');
  const minutes = $derived(Math.round(durationHours * 60));
  const validDuration = $derived(Number.isSafeInteger(minutes) && minutes > 0);

  async function handleAdd() {
    if (!validDuration || saving) return;
    try {
      saving = true;
      error = '';
      await timeTracking.add(owner, repo, issueNumber, {
        duration_minutes: minutes,
        description: description || undefined,
      });
      durationHours = 1;
      description = '';
      await onAdded();
    } catch (e) {
      error = toErrorMessage(e, t('time_tracking.add_failed'));
    } finally {
      saving = false;
    }
  }
</script>

<div class="form-card surface">
  <h3>{t('repo.time_tracking.add_entry')}</h3>

  {#if error}
    <ErrorBanner message={error} />
  {/if}

  <div class="form-row">
    <FormField id="tt-dur" label={t('time_tracking.duration_hours')}>
      {#snippet children()}
        <input
          id="tt-dur"
          type="number"
          min="0.25"
          step="0.25"
          bind:value={durationHours}
          disabled={saving}
        />
      {/snippet}
    </FormField>
    <div class="form-group flex-grow">
      <label for="tt-desc">{t('time_tracking.note')}</label>
      <input
        id="tt-desc"
        type="text"
        placeholder={t('common.optional')}
        bind:value={description}
        disabled={saving}
      />
    </div>
    <div class="form-action">
      <button class="btn-primary" onclick={handleAdd} disabled={saving || !validDuration}>
        {saving ? '…' : t('common.add')}
      </button>
    </div>
  </div>
</div>

<style>
  .form-card {
    padding: 16px;
    margin-bottom: 20px;
  }

  h3 {
    margin: 0 0 12px;
  }

  .form-row {
    display: flex;
    gap: 12px;
    align-items: flex-end;
    flex-wrap: wrap;
  }

  .form-row :global(.form-group > label) {
    font-size: 11px;
    font-weight: 600;
    color: var(--text-secondary);
    text-transform: uppercase;
  }

  .form-row input[type='number'] {
    width: 90px;
  }

  .flex-grow {
    flex: 1;
  }

  .form-action {
    display: flex;
    align-items: flex-end;
  }

</style>
