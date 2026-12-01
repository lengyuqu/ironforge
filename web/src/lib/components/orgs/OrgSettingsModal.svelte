<script lang="ts">
  import { orgs } from '$lib/api/client.svelte';
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import FormField from '$lib/components/FormField.svelte';
  import Modal from '$lib/components/Modal.svelte';
  import { createT } from '$lib/i18n';
  import type { Organization, OrganizationDetails } from '$lib/types/entities';
  import { toErrorMessage } from '$lib/utils/error';

  let { organization, onClose, onUpdated, onDeleted }: {
    organization: OrganizationDetails;
    onClose: () => void;
    onUpdated: (organization: Organization) => void;
    onDeleted: () => void;
  } = $props();

  const t = createT();
  let displayName = $derived(organization.display_name ?? '');
  let description = $derived(organization.description ?? '');
  let visibility = $derived(organization.visibility);
  let confirmingDelete = $state(false);
  let saving = $state(false);
  let error = $state('');

  async function save() {
    if (saving) return;
    saving = true;
    error = '';
    try {
      const updated = await orgs.update(organization.name, {
        display_name: displayName.trim(),
        description: description.trim(),
        visibility,
      });
      onUpdated(updated);
      onClose();
    } catch (e) {
      error = toErrorMessage(e, t('common.unknown_error'));
    } finally {
      saving = false;
    }
  }

  async function deleteOrg() {
    if (saving) return;
    saving = true;
    error = '';
    try {
      await orgs.delete(organization.name);
      onClose();
      onDeleted();
    } catch (e) {
      error = toErrorMessage(e, t('common.unknown_error'));
    } finally {
      saving = false;
    }
  }
</script>

<Modal
  open={true}
  title={confirmingDelete ? t('orgs.delete') : t('orgs.settings')}
  submitLabel={saving ? t('common.loading') : confirmingDelete ? t('orgs.delete') : t('common.save')}
  submitVariant={confirmingDelete ? 'danger' : 'primary'}
  busy={saving}
  {onClose}
  onSubmit={confirmingDelete ? deleteOrg : organization.can_edit ? save : undefined}
>
  {#if error}
    <ErrorBanner message={error} />
  {/if}

  {#if confirmingDelete}
    <p>{t('orgs.delete_warning', { name: organization.name })}</p>
  {:else}
    {#if organization.can_edit}
      <FormField label={t('orgs.display_name')}>
        {#snippet children({ id })}
          <input {id} type="text" bind:value={displayName} />
        {/snippet}
      </FormField>
      <FormField label={t('orgs.description')}>
        {#snippet children({ id })}
          <textarea {id} bind:value={description} rows="3"></textarea>
        {/snippet}
      </FormField>
      <FormField label={t('orgs.visibility')}>
        {#snippet children({ id })}
          <select {id} bind:value={visibility}>
            <option value="public">{t('orgs.visibility_public')}</option>
            <option value="private">{t('orgs.visibility_private')}</option>
          </select>
        {/snippet}
      </FormField>
    {/if}
    {#if organization.can_delete}
      <button
        type="button"
        class="btn-danger"
        disabled={saving}
        onclick={() => { error = ''; confirmingDelete = true; }}
      >{t('orgs.delete')}</button>
    {/if}
  {/if}
</Modal>
