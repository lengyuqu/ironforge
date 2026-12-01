import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, fireEvent, waitFor } from '@testing-library/svelte';
import { tick } from 'svelte';

vi.mock('$app/navigation', () => ({ beforeNavigate: vi.fn(), goto: vi.fn() }));

vi.mock('$lib/i18n', () => ({
  createT: () => (key: string, fallbackOrParams?: string | Record<string, unknown>) =>
    typeof fallbackOrParams === 'string' ? fallbackOrParams : key,
}));

const pullsCreate = vi.fn();
const pullsCompare = vi.fn();
const pullsTemplate = vi.fn();
const reposBranches = vi.fn();
const milestonesList = vi.fn();
vi.mock('$lib/api/client.svelte', () => ({
  pulls: {
    create: (...a: unknown[]) => pullsCreate(...a),
    compare: (...a: unknown[]) => pullsCompare(...a),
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
  [pullsCreate, pullsCompare, pullsTemplate, reposBranches, milestonesList].forEach((f) => f.mockReset());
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
  it('compares a slash branch without submitting and clears the preview after a branch change', async () => {
    reposBranches.mockResolvedValue([
      ...BRANCHES,
      { name: 'feature/docs', is_default: false },
    ]);
    pullsCompare.mockResolvedValue({
      commits: [{ sha: 'a'.repeat(40), title: 'Add documentation' }],
      commits_truncated: false,
      existing_open_pull_requests: [12],
      diff: {
        base_branch: 'main',
        head_branch: 'feature/docs',
        files_changed: [{
          path: 'docs.md', status: 'added', additions: 1, deletions: 0, patch: null,
          lines: [{ kind: 'addition', content: 'A new line', old_line: null, new_line: 1 }],
        }],
        stats: { total_additions: 1, total_deletions: 0, files_changed: 1 },
      },
    });
    const { container } = render(PullCreateForm, { owner: 'o', repo: 'r', onCreated: () => {}, onCancel: () => {} });
    await screen.findAllByText('feature/docs');
    await fireEvent.change(headSelect(container), { target: { value: 'feature/docs' } });
    await fireEvent.click(screen.getByRole('button', { name: 'pulls.compare.action' }));

    expect(await screen.findByText(/Add documentation/)).toBeInTheDocument();
    expect(screen.getByRole('link', { name: '#12' })).toHaveAttribute('href', '/o/r/pulls/12');
    expect(screen.getByText(/A new line/)).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'pulls.diff.add_comment' })).not.toBeInTheDocument();
    expect(pullsCompare).toHaveBeenCalledWith('o', 'r', 'main', 'feature/docs', expect.any(AbortSignal));
    expect(pullsCreate).not.toHaveBeenCalled();

    await fireEvent.change(headSelect(container), { target: { value: 'feature' } });
    expect(screen.queryByText(/Add documentation/)).not.toBeInTheDocument();
  });

  it('renders the form with from/into branch selectors', async () => {
    render(PullCreateForm, { owner: 'o', repo: 'r', onCreated: () => {}, onCancel: () => {} });
    expect(screen.getByText('pulls.create_form.title')).toBeInTheDocument();
    expect(screen.getByText('pulls.create_form.from')).toBeInTheDocument();
    // both selects list the same two branches
    expect(await screen.findAllByText('feature')).toHaveLength(2);
    expect(screen.getByText('main')).toBeInTheDocument();
  });

  it('uses the branch pair carried over from comparison', async () => {
    reposBranches.mockResolvedValue([...BRANCHES, { name: 'review/topic+qa', is_default: false }]);
    const { container } = render(PullCreateForm, {
      owner: 'o', repo: 'r', initialBase: 'feature', initialHead: 'review/topic+qa',
      onCreated: () => {}, onCancel: () => {},
    });
    await screen.findAllByText('review/topic+qa');
    expect(headSelect(container).value).toBe('review/topic+qa');
    expect(container.querySelectorAll('select')[1].value).toBe('feature');

    await fireEvent.input(titleInput(container), { target: { value: 'Review docs' } });
    await fireEvent.click(screen.getByText('pulls.create_form.submit'));
    await waitFor(() => expect(pullsCreate).toHaveBeenCalledWith('o', 'r', expect.objectContaining({
      head_branch: 'review/topic+qa', base_branch: 'feature',
    })));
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
