<script lang="ts">
  // Create/edit milestone modal — self-contained: submits through the
  // milestones API and reports success via toast. Inline formError stays
  // inside the modal. due_date uses datetime-local input (local timezone)
  // and is converted to RFC 3339 on submit.
  import { untrack } from 'svelte';
  import FormField from '$lib/components/FormField.svelte';
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import Modal from '$lib/components/Modal.svelte';
  import { milestones } from '$lib/api/client.svelte';
  import { createT } from '$lib/i18n';
  import { toast } from '$lib/components/toast.svelte';
  import { toErrorMessage } from '$lib/utils/error';
  import type { Milestone } from '$lib/types/entities';

  interface Props {
    owner: string;
    repo: string;
    /** Milestone being edited, or null when creating. */
    milestone: Milestone | null;
    onClose: () => void;
    onSaved: () => void;
  }

  let { owner, repo, milestone, onClose, onSaved }: Props = $props();

  const t = createT();

  const MAX_TITLE_LEN = 255;

  function formFromMilestone(m: Milestone | null) {
    return {
      title: m?.title ?? '',
      description: m?.description ?? '',
      dueDate: isoToLocalInput(m?.due_date ?? null),
      state: m?.state ?? 'open',
    };
  }

  let formData = $state(untrack(() => formFromMilestone(milestone)));
  let syncedMilestoneId = untrack(() => milestone?.id ?? null);
  let saving = $state(false);
  let formError = $state('');
  let titleError = $state('');

  $effect(() => {
    const nextId = milestone?.id ?? null;
    if (nextId !== syncedMilestoneId) {
      syncedMilestoneId = nextId;
      formData = formFromMilestone(milestone);
    }
  });

  /** RFC 3339 → datetime-local input value (local timezone). */
  function isoToLocalInput(iso: string | null | undefined): string {
    if (!iso) return '';
    const d = new Date(iso);
    if (Number.isNaN(d.getTime())) return '';
    const pad = (n: number) => String(n).padStart(2, '0');
    return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}T${pad(d.getHours())}:${pad(d.getMinutes())}`;
  }


  async function handleSave() {
    if (!formData.title.trim()) {
      titleError = t('settings.milestone_title_required', 'Title is required');
      return;
    }
    if (formData.title.length > MAX_TITLE_LEN) {
      titleError = t('settings.milestone_title_too_long', 'Title is too long');
      return;
    }

    try {
      saving = true;
      formError = '';

      const dueIso = formData.dueDate ? new Date(formData.dueDate).toISOString() : null;

      if (milestone) {
        await milestones.update(owner, repo, milestone.id, {
          title: formData.title.trim(),
          description: formData.description.trim() || null,
          state: formData.state,
          // null clears the due date (backend: Some(None) semantics).
          due_date: formData.dueDate ? dueIso : null,
        });
        toast.success(t('settings.save_milestone', 'Milestone saved'));
      } else {
        await milestones.create(owner, repo, {
          title: formData.title.trim(),
          description: formData.description.trim() || undefined,
          due_date: dueIso ?? undefined,
          state: formData.state,
        });
        toast.success(t('settings.create_milestone', 'Milestone created'));
      }

      onClose();
      onSaved();
    } catch (e: unknown) {
      formError = toErrorMessage(e, t('errors.update_failed', 'Update failed'));
    } finally {
      saving = false;
    }
  }
</script>

<Modal
  open={true}
  title={milestone ? t('settings.edit_milestone') : t('settings.new_milestone')}
  submitLabel={saving
    ? t('common.loading')
    : milestone
      ? t('settings.save_milestone')
      : t('settings.create_milestone')}
  busy={saving}
  {onClose}
  onSubmit={handleSave}
>
  {#if formError}
    <ErrorBanner message={formError} />
  {/if}

  <FormField id="milestone-title" label={t('settings.milestone_title')} error={titleError}>
    {#snippet children({ id, describedBy, invalid })}
      <input
        {id}
        type="text"
        bind:value={formData.title}
        oninput={() => (titleError = '')}
        maxlength={MAX_TITLE_LEN}
        disabled={saving}
        aria-invalid={invalid ? 'true' : undefined}
        aria-describedby={describedBy}
        data-autofocus
      />
    {/snippet}
  </FormField>

  <FormField id="milestone-desc" label={t('settings.milestone_desc')}>
    {#snippet children({ id })}
      <input {id} type="text" bind:value={formData.description} disabled={saving} />
    {/snippet}
  </FormField>

  <div class="form-row">
    <FormField id="milestone-due" label={t('settings.milestone_due')}>
      {#snippet children({ id })}
        <input {id} type="datetime-local" bind:value={formData.dueDate} disabled={saving} />
      {/snippet}
    </FormField>
    <FormField id="milestone-state" label={t('settings.milestone_state')}>
      {#snippet children({ id })}
        <select {id} bind:value={formData.state} disabled={saving}>
          <option value="open">{t('issues.state_label.open')}</option>
          <option value="closed">{t('issues.state_label.closed')}</option>
        </select>
      {/snippet}
    </FormField>
  </div>
</Modal>

<style>




</style>
