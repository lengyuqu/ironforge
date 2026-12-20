<script lang="ts">
  // Deleting an account also removes its collaboration records. The server
  // answers what would go before anything is deleted, so the administrator sees
  // the consequences instead of discovering them afterwards.
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import Modal from '$lib/components/Modal.svelte';
  import LoadingState from '$lib/components/LoadingState.svelte';
  import { admin, type AdminUser, type UserCollaborationImpact } from '$lib/api/client.svelte';
  import { toErrorMessage } from '$lib/utils/error';
  import { createT } from '$lib/i18n';

  const t = createT();

  let {
    user,
    onClose,
    onDeleted,
  }: {
    user: AdminUser;
    onClose: () => void;
    onDeleted: () => void | Promise<void>;
  } = $props();

  let saving = $state(false);
  let error = $state('');
  let impact = $state<UserCollaborationImpact | null>(null);
  let impactLoading = $state(true);
  let impactError = $state('');

  $effect(() => {
    void loadImpact();
  });

  async function loadImpact() {
    try {
      impactLoading = true;
      impactError = '';
      impact = await admin.userCollaborationImpact(user.id);
    } catch (e) {
      impactError = toErrorMessage(e, t('admin.users.impact_failed'));
      impact = null;
    } finally {
      impactLoading = false;
    }
  }

  async function handleDelete() {
    saving = true;
    error = '';
    try {
      await admin.deleteUser(user.id);
      onClose();
      await onDeleted();
    } catch (e) {
      error = toErrorMessage(e, t('errors.load_failed'));
    } finally {
      saving = false;
    }
  }
</script>

<Modal
  open={true}
  title={t('admin.users.delete_confirm')}
  submitLabel={saving ? t('common.loading') : t('common.delete')}
  submitVariant="danger"
  busy={saving}
  {onClose}
  onSubmit={handleDelete}
>
  <p class="message">{t('admin.users.delete_warning', { username: user.username })}</p>

  {#if impactLoading}
    <LoadingState compact />
  {:else if impactError}
    <p class="impact-error">{impactError}</p>
  {:else if impact}
    <div class="impact surface">
      <strong>{t('admin.users.impact_title')}</strong>
      <ul class="impact-list">
        <li>{t('admin.users.impact_sessions', { count: impact.sessions_removed })}</li>
        <li>{t('admin.users.impact_tasks', { count: impact.owned_tasks_removed })}</li>
        <li>
          {t('admin.users.impact_children', {
            count: impact.removed_with_owned_tasks.messages + impact.removed_with_owned_tasks.handoffs,
          })}
        </li>
        <li>{t('admin.users.impact_messages', { count: impact.messages_in_other_tasks_removed })}</li>
      </ul>
      <p class="impact-note">{impact.deletion_semantics}</p>
    </div>
  {/if}

  {#if error}
    <ErrorBanner message={error} />
  {/if}
</Modal>

<style>
  .message {
    margin: 0 0 12px;
    color: var(--text-secondary);
  }

  .impact {
    padding: 12px 14px;
    margin-bottom: 12px;
  }

  .impact-list {
    margin: 8px 0 0;
    padding-left: 18px;
    color: var(--text-secondary);
    font-size: 13px;
  }

  .impact-note {
    margin: 8px 0 0;
    color: var(--text-muted);
    font-size: 12px;
  }

  .impact-error {
    margin: 0 0 12px;
    color: var(--text-muted);
    font-size: 12px;
  }
</style>