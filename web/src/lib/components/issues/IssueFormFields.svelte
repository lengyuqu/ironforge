<script lang="ts">
  import type { IssueFormAnswers, IssueFormField } from '$lib/api/issues';
  import { createT } from '$lib/i18n';
  import { renderMarkdown } from '$lib/utils/markdown';

  let { fields, answers, invalid, disabled, onAnswer }: {
    fields: IssueFormField[];
    answers: IssueFormAnswers;
    invalid: { field: string; message: string } | null;
    disabled: boolean;
    onAnswer: (field: string, answer: string | number[]) => void;
  } = $props();

  const t = createT();
  const prefix = $props.id();

  function toggle(field: string, index: number, checked: boolean) {
    const current = answers[field];
    const choices = Array.isArray(current) ? current : [];
    onAnswer(field, checked ? [...choices, index] : choices.filter((value) => value !== index));
  }
</script>

{#each fields.filter((field) => field.show_on_form) as field (field.id)}
  {@const id = `${prefix}-${field.id}`}
  {@const message = invalid?.field === field.id ? invalid.message : ''}
  {@const describedBy = [field.description && `${id}-hint`, message && `${id}-error`].filter(Boolean).join(' ') || undefined}
  {@const answer = answers[field.id]}
  {@const text = typeof answer === 'string' ? answer : ''}
  {@const selected = Array.isArray(answer) ? answer : []}
  {#if field.type === 'markdown'}
    <!-- renderMarkdown is the shared sanitizer for repository Markdown. -->
    <div class="markdown-body">{@html renderMarkdown(field.value)}</div>
  {:else}
    <fieldset class="issue-form-field" data-issue-field={field.id} {disabled}>
      <legend class:screen-reader={field.hide_label}>
        {field.label}{#if field.required}<span aria-hidden="true"> *</span>{/if}
      </legend>
      {#if field.description}
        <!-- renderMarkdown is the shared sanitizer for repository Markdown. -->
        <div class="markdown-body field-hint" id={`${id}-hint`}>{@html renderMarkdown(field.description)}</div>
      {/if}
      {#if field.type === 'input'}
        <input type="text" value={text} placeholder={field.placeholder} required={field.required}
          maxlength="65536" inputmode={field.is_number ? 'decimal' : undefined} aria-label={field.label}
          aria-invalid={Boolean(message)} aria-describedby={describedBy}
          oninput={(event) => onAnswer(field.id, event.currentTarget.value)} />
      {:else if field.type === 'textarea'}
        <textarea value={text} placeholder={field.placeholder} required={field.required}
          rows="5" maxlength="65536" aria-label={field.label} aria-invalid={Boolean(message)} aria-describedby={describedBy}
          oninput={(event) => onAnswer(field.id, event.currentTarget.value)}></textarea>
      {:else if field.type === 'dropdown'}
        <select multiple={field.multiple} value={field.multiple ? selected : selected[0]}
          required={field.required} aria-label={field.label} aria-invalid={Boolean(message)} aria-describedby={describedBy}
          onchange={(event) => onAnswer(field.id, Array.from(event.currentTarget.selectedOptions)
            .filter((option) => option.value !== '').map((option) => Number(option.value)))}>
          {#if !field.multiple}<option value="">{t('issues.forms.select_option')}</option>{/if}
          {#each field.options as option, index}
            <option value={index}>{option.label}</option>
          {/each}
        </select>
      {:else}
        <div class="issue-form-checkboxes" role="group" aria-label={field.label} aria-describedby={describedBy}>
          {#each field.options as option, index}
            {#if option.show_on_form}
              <label>
                <input type="checkbox" checked={selected.includes(index)} required={option.required}
                  aria-invalid={Boolean(message)} aria-describedby={describedBy}
                  onchange={(event) => toggle(field.id, index, event.currentTarget.checked)} />
                <span>{option.label}{#if option.required}<span aria-hidden="true"> *</span>{/if}</span>
              </label>
            {/if}
          {/each}
        </div>
      {/if}
      {#if message}<p class="field-error" role="alert" id={`${id}-error`}>{message}</p>{/if}
    </fieldset>
  {/if}
{/each}

<style>
  .issue-form-field {
    border: 0;
    padding: 0;
    margin: 0;
    min-width: 0;
  }
  legend {
    padding: 0;
    margin-bottom: 6px;
    font-size: 13px;
    font-weight: 600;
  }
  .field-hint {
    color: var(--text-secondary);
    font-size: 13px;
    margin-bottom: 6px;
  }
  .field-hint :global(p) {
    margin: 0;
  }
  textarea, input[type="text"], select {
    display: block;
    width: 100%;
    max-width: 100%;
  }
  .issue-form-checkboxes {
    display: grid;
    gap: 6px;
  }
  .issue-form-checkboxes label {
    display: flex;
    align-items: flex-start;
    gap: 8px;
    font-size: 14px;
  }
  .field-error { margin: 6px 0 0; }
  .screen-reader {
    position: absolute;
    width: 1px;
    height: 1px;
    padding: 0;
    overflow: hidden;
    clip-path: inset(50%);
    white-space: nowrap;
  }
</style>
