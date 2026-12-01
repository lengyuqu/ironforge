<script lang="ts">
  import { admin } from '$lib/api/client.svelte';
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import FormField from '$lib/components/FormField.svelte';
  import Modal from '$lib/components/Modal.svelte';
  import { toast } from '$lib/components/toast.svelte';
  import { createT } from '$lib/i18n';
  import { toErrorMessage } from '$lib/utils/error';

  let { onClose, onCreated }: {
    onClose: () => void;
    onCreated: () => void | Promise<void>;
  } = $props();

  const t = createT();
  let username = $state('');
  let email = $state('');
  let password = $state('');
  let saving = $state(false);
  let error = $state('');
  let canSubmit = $derived(!!username.trim() && !!email.trim() && !!password);

  async function createUser() {
    if (saving || !canSubmit) return;
    saving = true;
    error = '';
    try {
      const user = await admin.createUser({
        username: username.trim(),
        email: email.trim(),
        password,
      });
      toast.success(t('admin.users.created', { username: user.username }));
      onClose();
      await onCreated();
    } catch (e) {
      error = toErrorMessage(e, t('errors.create_failed'));
    } finally {
      saving = false;
    }
  }
</script>

<Modal
  open={true}
  title={t('admin.users.create')}
  submitLabel={saving ? t('common.loading') : t('admin.users.create')}
  submitDisabled={!canSubmit}
  busy={saving}
  {onClose}
  onSubmit={createUser}
>
  {#if error}
    <ErrorBanner message={error} />
  {/if}

  <FormField label={t('auth.register.username')} required>
    {#snippet children({ id })}
      <input {id} type="text" bind:value={username} autocomplete="off" />
    {/snippet}
  </FormField>
  <FormField label={t('auth.register.email')} required>
    {#snippet children({ id })}
      <input {id} type="email" bind:value={email} autocomplete="off" />
    {/snippet}
  </FormField>
  <FormField label={t('auth.register.password')} required>
    {#snippet children({ id })}
      <input {id} type="password" bind:value={password} autocomplete="new-password" />
    {/snippet}
  </FormField>
</Modal>
