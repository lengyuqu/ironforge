import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, fireEvent, waitFor } from '@testing-library/svelte';

vi.mock('$app/navigation', () => ({ beforeNavigate: vi.fn(), goto: vi.fn() }));

vi.mock('$lib/i18n', () => ({
  createT: () => (key: string, fallbackOrParams?: string | Record<string, unknown>) =>
    typeof fallbackOrParams === 'string' ? fallbackOrParams : key,
}));

const createMock = vi.fn();
const createFromFormMock = vi.fn();
const milestonesListMock = vi.fn();
vi.mock('$lib/api/client.svelte', () => ({
  issues: {
    create: (...a: unknown[]) => createMock(...a),
    createFromForm: (...a: unknown[]) => createFromFormMock(...a),
  },
  milestones: { list: (...a: unknown[]) => milestonesListMock(...a) },
}));

import IssueCreateForm from './IssueCreateForm.svelte';
import { ApiError } from '$lib/api/_base.svelte';

describe('IssueCreateForm.svelte', () => {
  beforeEach(() => {
    createMock.mockReset();
    createFromFormMock.mockReset();
    milestonesListMock.mockReset();
    createMock.mockResolvedValue({ number: 7 });
    milestonesListMock.mockResolvedValue([]);
  });

  it('keeps a pristine form quiet, then flags the title on submit and focuses it', async () => {
    render(IssueCreateForm, {
      owner: 'acme',
      repo: 'web',
      onCreated: vi.fn(),
      onCancel: vi.fn(),
    });

    expect(screen.queryByText('issues.create_form.title_required')).not.toBeInTheDocument();
    const title = screen.getByPlaceholderText('issues.create_form.title_placeholder');
    await waitFor(() => expect(document.activeElement).toBe(title));

    await fireEvent.click(screen.getByText('issues.create_form.submit'));
    expect(await screen.findByText('issues.create_form.title_required')).toBeInTheDocument();
    expect(title).toHaveAttribute('aria-invalid', 'true');
    await waitFor(() => expect(document.activeElement).toBe(title));
    expect(createMock).not.toHaveBeenCalled();
  });

  it('submits trimmed labels and assignees and clears on success', async () => {
    const onCreated = vi.fn().mockResolvedValue(undefined);
    render(IssueCreateForm, {
      owner: 'acme',
      repo: 'web',
      onCreated,
      onCancel: vi.fn(),
    });

    await fireEvent.input(screen.getByPlaceholderText('issues.create_form.title_placeholder'), {
      target: { value: 'Bug report' },
    });
    await fireEvent.input(screen.getByPlaceholderText('issues.create_form.labels_placeholder'), {
      target: { value: ' x , y ' },
    });
    await fireEvent.input(screen.getByPlaceholderText('issues.create_form_assignees_placeholder'), {
      target: { value: ' u ' },
    });
    await fireEvent.click(screen.getByText('issues.create_form.submit'));

    await waitFor(() =>
      expect(createMock).toHaveBeenCalledWith('acme', 'web', 'Bug report', undefined, ['x', 'y'], ['u'], undefined)
    );
    await waitFor(() => expect(onCreated).toHaveBeenCalledWith(7));
  });

  it('shows a form error and does not call onCreated when create fails', async () => {
    createMock.mockRejectedValue(new Error('boom'));
    const onCreated = vi.fn().mockResolvedValue(undefined);
    render(IssueCreateForm, {
      owner: 'acme',
      repo: 'web',
      onCreated,
      onCancel: vi.fn(),
    });

    await fireEvent.input(screen.getByPlaceholderText('issues.create_form.title_placeholder'), {
      target: { value: 'Bug report' },
    });
    await fireEvent.click(screen.getByText('issues.create_form.submit'));

    await waitFor(() => expect(screen.getByText('boom')).toBeInTheDocument());
    expect(onCreated).not.toHaveBeenCalled();
  });

  it('invokes onCancel when the cancel button is clicked', async () => {
    const onCancel = vi.fn();
    render(IssueCreateForm, {
      owner: 'acme',
      repo: 'web',
      onCreated: vi.fn(),
      onCancel,
    });

    await fireEvent.click(screen.getByText('issues.create_form.cancel'));
    expect(onCancel).toHaveBeenCalledTimes(1);
  });

  it('re-enables and focuses a structured field rejected by the server', async () => {
    createFromFormMock.mockRejectedValue(
      new ApiError('Reference: invalid format', 400, 'INVALID_ISSUE_FORM', { field: 'reference' })
    );
    const onCreated = vi.fn();
    render(IssueCreateForm, {
      owner: 'acme',
      repo: 'web',
      initialTitle: 'Report',
      templateForm: {
        file_name: '.gitea/ISSUE_TEMPLATE/report.yaml',
        form: {
          version: 'current',
          fields: [{
            id: 'reference', type: 'input', label: 'Reference', description: '',
            placeholder: '', value: '', required: true, is_number: false,
            render: '', show_on_form: true, hide_label: false, multiple: false,
            options: [], default: null,
          }],
        },
      },
      onCreated,
      onCancel: vi.fn(),
    });
    const field = screen.getByRole('textbox', { name: 'Reference' });
    await fireEvent.input(field, { target: { value: 'invalid' } });
    await fireEvent.click(screen.getByText('issues.create_form.submit'));
    expect(await screen.findByText('Reference: invalid format')).toBeInTheDocument();
    await waitFor(() => expect(field).toHaveFocus());
    expect(field).toBeEnabled();
    expect(field).toHaveValue('invalid');
    expect(createMock).not.toHaveBeenCalled();
    expect(onCreated).not.toHaveBeenCalled();
  });

  it('still requires a title when it is only whitespace', async () => {
    render(IssueCreateForm, {
      owner: 'acme',
      repo: 'web',
      onCreated: vi.fn(),
      onCancel: vi.fn(),
    });

    await fireEvent.input(screen.getByPlaceholderText('issues.create_form.title_placeholder'), {
      target: { value: '   ' },
    });
    expect(screen.getByText('issues.create_form.title_required')).toBeInTheDocument();
    const submit = screen.getByText('issues.create_form.submit').closest('button') as HTMLButtonElement;
    expect(submit.disabled).toBe(false);
  });
});
