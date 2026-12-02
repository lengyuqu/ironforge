<script lang="ts">
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import { tick } from 'svelte';
  import { issues, milestones } from '$lib/api/client.svelte';
  import { ApiError } from '$lib/api/_base.svelte';
  import type { IssueForm, IssueFormAnswers } from '$lib/api/issues';
  import IssueFormFields from './IssueFormFields.svelte';
  import { toErrorMessage } from '$lib/utils/error';
  import { useUnsavedChangesGuard } from '$lib/utils/unsavedChanges.svelte';
  import { createT } from '$lib/i18n';
  import type { Milestone } from '$lib/types/entities';

  const t = createT();

  let {
    owner,
    repo,
    initialTitle = '',
    initialBody = '',
    initialLabels = '',
    initialAssignees = '',
    templateForm,
    onCreated,
    onCancel,
  }: {
    owner: string;
    repo: string;
    initialTitle?: string;
    initialBody?: string;
    initialLabels?: string;
    initialAssignees?: string;
    templateForm?: { file_name: string; form: IssueForm };
    onCreated: (number: number) => void | Promise<void>;
    onCancel: () => void;
  } = $props();

  // Q6.3: Client-side form validation
  const MAX_TITLE_LEN = 255;
  const MAX_BODY_LEN = 65536;

  let newTitle = $derived(initialTitle);
  let newBody = $derived(initialBody);
  let newLabels = $derived(initialLabels);
  let newAssignees = $derived(initialAssignees);
  const initialAnswers = $derived<IssueFormAnswers>(Object.fromEntries(
    (templateForm?.form.fields ?? []).filter((field) => field.show_on_form && field.type !== 'markdown')
      .map((field) => [
        field.id,
        field.type === 'dropdown' ? (field.default === null ? [] : [field.default])
          : field.type === 'checkboxes' ? [] : field.value,
      ]),
  ));
  let answers = $derived(initialAnswers);
  let fieldError = $state<{ field: string; message: string } | null>(null);
  let openMilestones = $state<Milestone[]>([]);
  let selectedMilestone = $state<number | ''>('');
  let submitting = $state(false);
  let formError = $state('');
  const dirty = $derived.by(
    () =>
      newTitle !== initialTitle ||
      newBody !== initialBody ||
      newLabels !== initialLabels ||
      newAssignees !== initialAssignees ||
      JSON.stringify(answers) !== JSON.stringify(initialAnswers),
  );
  const guard = useUnsavedChangesGuard(() => dirty);

  let titleError = $derived(
    newTitle.trim().length === 0
      ? t('issues.create_form.title_required')
      : newTitle.length > MAX_TITLE_LEN
        ? t('issues.create_form.title_too_long', { max: MAX_TITLE_LEN })
        : ''
  );
  let bodyError = $derived(
    newBody.length > MAX_BODY_LEN
      ? t('issues.create_form.body_too_long', { max: MAX_BODY_LEN })
      : ''
  );
  let canSubmit = $derived(titleError === '' && bodyError === '');

  // Errors appear once a field was edited/left or a submit was attempted —
  // never on a pristine form.
  let attempted = $state(false);
  let touched = $state({ title: false, body: false });
  let showTitleError = $derived(titleError !== '' && (attempted || touched.title));
  let showBodyError = $derived(bodyError !== '' && (attempted || touched.body));
  let formEl = $state<HTMLFormElement | null>(null);
  let titleEl = $state<HTMLInputElement | null>(null);

  // The form is revealed by a user action; start typing right away.
  $effect(() => {
    titleEl?.focus();
  });

  $effect(() => {
    loadMilestones();
  });

  async function loadMilestones() {
    try {
      const list = await milestones.list(owner, repo);
      openMilestones = list.filter((m) => m.state === 'open');
    } catch {
      // Degrade gracefully — the selector just stays empty.
      openMilestones = [];
    }
  }

  async function handleCreate(e: Event) {
    e.preventDefault();
    if (submitting) return;
    if (!canSubmit) {
      attempted = true;
      await tick();
      formEl?.querySelector<HTMLElement>('[aria-invalid="true"]')?.focus();
      return;
    }
    fieldError = null;
    formError = '';
    if (templateForm) {
      for (const field of templateForm.form.fields) {
        if (!field.show_on_form || field.type === 'markdown') continue;
        const answer = answers[field.id];
        const empty = typeof answer === 'string' ? !answer.trim() : !answer?.length;
        const missedOption = field.type === 'checkboxes' && field.options.some(
          (option, index) => option.required && !(Array.isArray(answer) && answer.includes(index)),
        );
        if ((field.required && empty) || missedOption) {
          fieldError = {
            field: field.id,
            message: t(missedOption ? 'issues.forms.required_checkboxes' : 'issues.forms.required'),
          };
          await focusFieldError();
          return;
        }
      }
    }
    try {
      submitting = true;
      const labels = newLabels ? newLabels.split(',').map((l) => l.trim()).filter(Boolean) : undefined;
      const assignees = newAssignees
        ? newAssignees.split(',').map((a) => a.trim()).filter(Boolean)
        : undefined;
      await guard.suspend(async () => {
        const milestone = selectedMilestone === '' ? undefined : selectedMilestone;
        const issue = templateForm ? await issues.createFromForm(owner, repo, {
          title: newTitle,
          labels,
          assignees,
          milestone_id: milestone,
          issue_form: {
            file_name: templateForm.file_name,
            version: templateForm.form.version,
            answers,
          },
        }) : await issues.create(
          owner,
          repo,
          newTitle,
          newBody || undefined,
          labels,
          assignees,
          milestone,
        );
        await onCreated(issue.number);
      });
    } catch (err) {
      if (err instanceof ApiError && err.reason === 'ISSUE_FORM_CHANGED') {
        formError = t('issues.forms.changed');
      } else if (err instanceof ApiError && err.code === 'INVALID_ISSUE_FORM' && isFieldError(err.details)) {
        fieldError = { field: err.details.field, message: err.message };
      } else {
        formError = toErrorMessage(err, t('errors.create_failed', 'Create failed'));
      }
    } finally {
      submitting = false;
      if (fieldError) await focusFieldError();
    }
  }

  function isFieldError(details: unknown): details is { field: string } {
    return typeof details === 'object' && details !== null && 'field' in details &&
      typeof details.field === 'string' && Object.hasOwn(answers, details.field);
  }

  function updateAnswer(field: string, answer: string | number[]) {
    answers = { ...answers, [field]: answer };
    if (fieldError?.field === field) fieldError = null;
  }

  async function focusFieldError() {
    await tick();
    formEl?.querySelector<HTMLElement>('[data-issue-field] [aria-invalid="true"]')?.focus();
  }
</script>

<div class="create-form gh-card">
  <form onsubmit={handleCreate} bind:this={formEl} novalidate>
    <label>
      {t('issues.create_form.title')}
      <input
        type="text"
        bind:value={newTitle}
        required
        maxlength={MAX_TITLE_LEN}
        placeholder={t('issues.create_form.title_placeholder')}
        oninput={() => (touched.title = true)}
        onblur={() => (touched.title = true)}
        aria-invalid={showTitleError ? 'true' : undefined}
        aria-describedby={showTitleError ? 'issue-title-error' : undefined}
        bind:this={titleEl}
      />
      {#if showTitleError}<span class="field-error" id="issue-title-error" role="alert">{titleError}</span>{/if}
    </label>
    {#if templateForm}
      <IssueFormFields fields={templateForm.form.fields} {answers} invalid={fieldError}
        disabled={submitting} onAnswer={updateAnswer} />
    {:else}
      <label>
        {t('issues.create_form.body')}
        <span class="optional">{t('issues.create_form.body_hint')}</span>
        <textarea
          bind:value={newBody}
          rows="6"
          maxlength={MAX_BODY_LEN}
          placeholder={t('issues.create_form.body_placeholder')}
          oninput={() => (touched.body = true)}
          onblur={() => (touched.body = true)}
          aria-invalid={showBodyError ? 'true' : undefined}
          aria-describedby={showBodyError ? 'issue-body-error' : undefined}
        ></textarea>
        {#if showBodyError}<span class="field-error" id="issue-body-error" role="alert">{bodyError}</span>{/if}
      </label>
    {/if}
    <label>
      {t('issues.create_form.labels')}
      <span class="optional">{t('issues.create_form.labels_hint')}</span>
      <input
        type="text"
        bind:value={newLabels}
        placeholder={t('issues.create_form.labels_placeholder')}
      />
    </label>
    <label>
      {t('issues.create_form_assignees')}
      <span class="optional">{t('issues.create_form_assignees_hint')}</span>
      <input
        type="text"
        bind:value={newAssignees}
        placeholder={t('issues.create_form_assignees_placeholder')}
      />
    </label>
    <label>
      {t('issues.create_form_milestone')}
      <span class="optional">{t('issues.create_form_milestone_hint')}</span>
      <select bind:value={selectedMilestone}>
        <option value="">{t('issues.create_form_milestone_none')}</option>
        {#each openMilestones as m (m.id)}
          <option value={m.id}>{m.title}</option>
        {/each}
      </select>
    </label>

    {#if formError}
      <ErrorBanner message={formError} />
    {/if}

    <div class="form-actions">
      <button type="submit" class="btn-primary" disabled={submitting}>
        {submitting ? t('common.loading') : t('issues.create_form.submit')}
      </button>
      <button type="button" class="btn-secondary" onclick={onCancel}>
        {t('issues.create_form.cancel')}
      </button>
    </div>
  </form>
</div>

<style>
  .create-form {
    padding: 20px;
    margin-bottom: 24px;
  }

  form {
    display: flex;
    flex-direction: column;
    gap: 14px;
  }

  label {
    display: flex;
    flex-direction: column;
    gap: 6px;
    font-size: 13px;
    font-weight: 600;
  }

  .optional {
    font-weight: 400;
    color: var(--text-muted);
  }

  textarea {
    resize: vertical;
  }
</style>
