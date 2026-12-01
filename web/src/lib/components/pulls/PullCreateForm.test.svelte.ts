import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, fireEvent, waitFor } from '@testing-library/svelte';
import { tick } from 'svelte';

vi.mock('$app/navigation', () => ({ beforeNavigate: vi.fn(), goto: vi.fn() }));

vi.mock('$lib/i18n', () => ({
  createT: () => (key: string, fallbackOrParams?: string | Record<string, unknown>) =>
    typeof fallbackOrParams === 'string' ? fallbackOrParams : key,
}));

const pullsCreate = vi.fn();
const pullsTemplate = vi.fn();
const reposBranches = vi.fn();
const milestonesList = vi.fn();
vi.mock('$lib/api/client.svelte', () => ({
  pulls: {
    create: (...a: unknown[]) => pullsCreate(...a),
    template: (...a: unknown[]) => pullsTemplate(...a),
  },
  repos: {
    branches: (...a: unknown[]) => reposBranches(...a),
  },
  milestones: {
    list: (...a: unknown[]) => milestonesList(...a),
  },
}));

const toastError = vi.fn();
vi.mock('$lib/components/toast.svelte', () => ({
  toast: { success: vi.fn(), error: (...a: unknown[]) => toastError(...a) },
}));

import PullCreateForm from './PullCreateForm.svelte';

const BRANCHES = [
  { name: 'feature', is_default: false },
  { name: 'main', is_default: true },
];

beforeEach(() => {
  [pullsCreate, pullsTemplate, reposBranches, milestonesList].forEach((f) => f.mockReset());
  toastError.mockClear();
  pullsCreate.mockResolvedValue({ number: 7 });
  pullsTemplate.mockResolvedValue(undefined);
  reposBranches.mockResolvedValue(BRANCHES);
  milestonesList.mockResolvedValue([]);
});

function titleInput(container: HTMLElement): HTMLInputElement {
  return container.querySelector('input[type="text"]') as HTMLInputElement;
}
function headSelect(container: HTMLElement): HTMLSelectElement {
  return container.querySelectorAll('select')[0] as HTMLSelectElement;
}

describe('PullCreateForm.svelte', () => {
  it('renders the form with from/into branch selectors', async () => {
    render(PullCreateForm, { owner: 'o', repo: 'r', onCreated: () => {}, onCancel: () => {} });
    expect(screen.getByText('pulls.create_form.title')).toBeInTheDocument();
    expect(screen.getByText('pulls.create_form.from')).toBeInTheDocument();
    // both selects list the same two branches
    expect(await screen.findAllByText('feature')).toHaveLength(2);
    expect(screen.getByText('main')).toBeInTheDocument();
  });

  it('does not create a PR until a title and head branch are provided, and says why', async () => {
    render(PullCreateForm, { owner: 'o', repo: 'r', onCreated: () => {}, onCancel: () => {} });
    await screen.findAllByText('feature');

    expect(screen.queryByText('pulls.create_form.title_required')).not.toBeInTheDocument();
    await fireEvent.click(screen.getByText('pulls.create_form.submit'));

    expect(await screen.findByText('pulls.create_form.title_required')).toBeInTheDocument();
    expect(screen.getByText('pulls.create_form.head_required')).toBeInTheDocument();
    expect(pullsCreate).not.toHaveBeenCalled();
  });

  it('labels the title field "title", not "description"', async () => {
    render(PullCreateForm, { owner: 'o', repo: 'r', onCreated: () => {}, onCancel: () => {} });
    await screen.findAllByText('feature');
    expect(screen.getByText('pulls.create_form.title_label')).toBeInTheDocument();
  });

  it('shows the required-title error once the title was edited and cleared', async () => {
    const { container } = render(PullCreateForm, { owner: 'o', repo: 'r', onCreated: () => {}, onCancel: () => {} });
    await screen.findAllByText('feature');
    await fireEvent.input(titleInput(container), { target: { value: 'x' } });
    await fireEvent.input(titleInput(container), { target: { value: '' } });
    expect(await screen.findByText('pulls.create_form.title_required')).toBeInTheDocument();
  });

  it('creates a PR with the chosen head branch, title and default base', async () => {
    const onCreated = vi.fn();
    const { container } = render(PullCreateForm, { owner: 'o', repo: 'r', onCreated, onCancel: () => {} });
    await screen.findAllByText('feature');
    await fireEvent.change(headSelect(container), { target: { value: 'feature' } });
    await fireEvent.input(titleInput(container), { target: { value: 'My new PR' } });

    expect((screen.getByText('pulls.create_form.submit') as HTMLButtonElement).disabled).toBe(false);
    await fireEvent.click(screen.getByText('pulls.create_form.submit'));

    await waitFor(() =>
      expect(pullsCreate).toHaveBeenCalledWith('o', 'r', {
        title: 'My new PR',
        body: undefined,
        head_branch: 'feature',
        base_branch: 'main',
        draft: false,
      })
    );
    await waitFor(() => expect(onCreated).toHaveBeenCalledWith(7));
  });

  it('uses the repository default branch and blocks identical refs', async () => {
    reposBranches.mockResolvedValue([
      { name: 'feature', is_default: false },
      { name: 'trunk', is_default: false },
    ]);
    const { container } = render(PullCreateForm, {
      owner: 'o', repo: 'r', defaultBranch: 'trunk', onCreated: () => {}, onCancel: () => {},
    });
    await screen.findByText(/trunk.*default_branch/);
    expect(screen.getByLabelText('pulls.create_form.into')).toHaveValue('trunk');
    await fireEvent.change(headSelect(container), { target: { value: 'trunk' } });
    await fireEvent.input(titleInput(container), { target: { value: 'Same branch' } });
    await fireEvent.click(screen.getByText('pulls.create_form.submit'));
    expect(screen.getByText('pulls.create_form.same_branch')).toBeInTheDocument();
    expect(pullsCreate).not.toHaveBeenCalled();
  });

  it('creates a draft PR when the draft checkbox is set', async () => {
    const onCreated = vi.fn();
    const { container } = render(PullCreateForm, { owner: 'o', repo: 'r', onCreated, onCancel: () => {} });
    await screen.findAllByText('feature');
    await fireEvent.change(headSelect(container), { target: { value: 'feature' } });
    await fireEvent.input(titleInput(container), { target: { value: 'Draft PR' } });
    await fireEvent.click(screen.getByLabelText('pulls.create_form.draft'));
    await fireEvent.click(screen.getByText('pulls.create_form.submit'));

    await waitFor(() =>
      expect(pullsCreate).toHaveBeenCalledWith('o', 'r', {
        title: 'Draft PR',
        body: undefined,
        head_branch: 'feature',
        base_branch: 'main',
        draft: true,
      })
    );
  });

  it('sends the chosen milestone id when creating a PR', async () => {
    milestonesList.mockResolvedValue([{ id: 5, repo_id: 1, title: 'v1', state: 'open' }]);
    const onCreated = vi.fn();
    const { container } = render(PullCreateForm, { owner: 'o', repo: 'r', onCreated, onCancel: () => {} });
    await screen.findAllByText('feature');
    await fireEvent.change(headSelect(container), { target: { value: 'feature' } });
    await fireEvent.input(titleInput(container), { target: { value: 'Milestoned PR' } });
    await screen.findByText('v1');
    const milestoneSelect = container.querySelectorAll('select')[2] as HTMLSelectElement;
    milestoneSelect.value = '5';
    await fireEvent.change(milestoneSelect);
    await tick();

    await fireEvent.click(screen.getByText('pulls.create_form.submit'));

    await waitFor(() =>
      expect(pullsCreate).toHaveBeenCalledWith('o', 'r', {
        title: 'Milestoned PR',
        body: undefined,
        head_branch: 'feature',
        base_branch: 'main',
        draft: false,
        milestone_id: 5,
      })
    );
  });

  it('shows an error banner when creation fails', async () => {
    pullsCreate.mockRejectedValue(new Error('branch conflict'));
    const { container } = render(PullCreateForm, { owner: 'o', repo: 'r', onCreated: () => {}, onCancel: () => {} });
    await screen.findAllByText('feature');
    await fireEvent.change(headSelect(container), { target: { value: 'feature' } });
    await fireEvent.input(titleInput(container), { target: { value: 'Broken' } });
    await fireEvent.click(screen.getByText('pulls.create_form.submit'));
    expect(await screen.findByText('branch conflict')).toBeInTheDocument();
  });

  it('calls onCancel when the cancel button is clicked', async () => {
    const onCancel = vi.fn();
    render(PullCreateForm, { owner: 'o', repo: 'r', onCreated: () => {}, onCancel });
    await fireEvent.click(screen.getByText('pulls.create_form.cancel'));
    expect(onCancel).toHaveBeenCalledTimes(1);
  });
});
