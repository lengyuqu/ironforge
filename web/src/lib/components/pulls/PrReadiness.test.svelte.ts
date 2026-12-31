import { beforeEach, describe, expect, it, vi } from 'vitest';
import { fireEvent, render, screen, waitFor } from '@testing-library/svelte';
import { pulls, type MergeReadiness } from '$lib/api/pulls';
import PrReadiness from './PrReadiness.svelte';

vi.mock('$lib/i18n', () => ({ createT: () => (key: string) => key }));
vi.mock('$lib/api/pulls', () => ({
  pulls: { mergeReadiness: vi.fn(), updateBranch: vi.fn() },
}));

const readiness: MergeReadiness = {
  number: 7,
  as_of: '2026-12-20T00:00:00Z',
  consistency: 'live',
  strategy: 'merge',
  state: 'open',
  head: { ref: 'feature', sha: 'abc123', state: 'present' },
  base: { ref: 'main', sha: 'def456', state: 'present' },
  merge: { state: 'clean', head_contains_base: false },
  branch_protection: { protected: true, blocked: true, blockers: 1, warnings: 1 },
  gates: [
    { gate: 'reviews', code: 'REQUIRED_APPROVALS_MISSING', result: 'FAIL', detail: 'need one more' },
    { gate: 'state', code: 'PR_OPEN', result: 'PASS' },
    { gate: 'signed_commits', code: 'SIGNATURES_UNKNOWN', result: 'UNKNOWN' },
    { gate: 'checks', code: 'CHECK_DELAYED', result: 'WARN' },
    { gate: 'reviews', code: 'CODEOWNERS_DISABLED', result: 'NOT_APPLICABLE' },
  ],
  unavailable: [],
  required_checks: null,
  ready: false,
  ready_reason: ['REQUIRED_APPROVALS_MISSING', 'MERGE_CONFLICT'],
  actions: [
    { method: 'POST', path: '/repos/alice/demo/pulls/7/update-branch', effect: 'update the head' },
  ],
  not_evaluated: [],
};

describe('PrReadiness.svelte', () => {
  beforeEach(() => {
    vi.mocked(pulls.mergeReadiness).mockReset().mockResolvedValue(readiness);
    vi.mocked(pulls.updateBranch).mockReset();
  });

  it('renders all server gate outcomes and sends the expected head for Update branch', async () => {
    vi.mocked(pulls.updateBranch).mockResolvedValue({ status: 'updated' });
    render(PrReadiness, { owner: 'alice', repo: 'demo', prNumber: 7 });

    expect(await screen.findByText('pulls.readiness.blocked')).toBeInTheDocument();
    expect(screen.getByText('REQUIRED_APPROVALS_MISSING')).toBeInTheDocument();
    expect(screen.getByText('MERGE_CONFLICT')).toBeInTheDocument();
    expect(screen.getByText('need one more').closest('li')).toHaveClass('fail');
    expect(screen.getByText('SIGNATURES_UNKNOWN').closest('li')).toHaveClass('unknown');
    expect(screen.getByText('CHECK_DELAYED').closest('li')).toHaveClass('warn');
    expect(screen.getByText('PR_OPEN').closest('li')).toHaveTextContent('pulls.readiness.passed');
    expect(screen.getByText('need one more').closest('li')).toHaveTextContent('pulls.readiness.failed');
    expect(screen.getByText('CODEOWNERS_DISABLED')).toBeInTheDocument();

    await fireEvent.click(screen.getByRole('button', { name: 'pulls.readiness.update_branch' }));
    await waitFor(() => expect(pulls.updateBranch).toHaveBeenCalledWith('alice', 'demo', 7, 'abc123'));
  });

  it('hides Update branch when the server omits the action despite a behind head', async () => {
    vi.mocked(pulls.mergeReadiness).mockResolvedValue({ ...readiness, actions: [] });
    render(PrReadiness, { owner: 'alice', repo: 'demo', prNumber: 7 });
    await screen.findByText('pulls.readiness.blocked');
    expect(screen.queryByRole('button', { name: 'pulls.readiness.update_branch' })).toBeNull();
  });

  it('requests an allowed strategy once and ignores earlier readiness responses', async () => {
    let resolveInitial!: (value: MergeReadiness) => void;
    vi.mocked(pulls.mergeReadiness)
      .mockReturnValueOnce(new Promise((resolve) => { resolveInitial = resolve; }))
      .mockResolvedValueOnce({ ...readiness, strategy: 'rebase', ready: true });
    render(PrReadiness, { owner: 'alice', repo: 'demo', prNumber: 7, methods: ['merge', 'rebase'] });

    const strategy = screen.getByRole('combobox');
    expect(screen.queryByRole('option', { name: 'pulls.merge.strategy.squash' })).toBeNull();
    await waitFor(() => expect(pulls.mergeReadiness).toHaveBeenCalledTimes(1));
    await fireEvent.change(strategy, { target: { value: 'rebase' } });
    expect(await screen.findByText('pulls.readiness.ready')).toBeInTheDocument();
    resolveInitial(readiness);
    await Promise.resolve();
    expect(screen.getByText('pulls.readiness.ready')).toBeInTheDocument();
    expect(pulls.mergeReadiness).toHaveBeenCalledTimes(2);
    expect(pulls.mergeReadiness).toHaveBeenLastCalledWith('alice', 'demo', 7, 'rebase');
  });
});
