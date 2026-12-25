import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, waitFor, fireEvent } from '@testing-library/svelte';

const mergeReadiness = vi.hoisted(() => vi.fn());
const updateBranch = vi.hoisted(() => vi.fn());

vi.mock('$lib/api/pulls', () => ({
  pulls: {
    mergeReadiness: (...a: unknown[]) => mergeReadiness(...a),
    updateBranch: (...a: unknown[]) => updateBranch(...a),
  },
}));

vi.mock('$lib/i18n', () => {
  const t = (key: string, params?: Record<string, unknown>) =>
    params && typeof params === 'object' ? `${key} ${JSON.stringify(params)}` : key;
  return { createT: () => t, t, formatDate: (iso: string) => `fmt(${iso})` };
});

vi.mock('$lib/components/toast.svelte', () => ({
  toast: { success: vi.fn(), error: vi.fn() },
}));

import PrReadiness from './PrReadiness.svelte';

/**
 * A readiness answer shaped exactly like the server's: `GateResult` is
 * serialised SCREAMING_SNAKE_CASE (rg-core `merge_gates::GateResult`), and
 * `actions` carries the call the server is willing to accept.
 */
function readiness(overrides: Record<string, unknown> = {}) {
  return {
    number: 7,
    as_of: '2026-12-21T00:00:00Z',
    consistency: 'live',
    strategy: 'merge',
    state: 'open',
    head: { ref: 'feature', sha: 'abc123', state: 'present', stored_sha: 'abc123' },
    base: { ref: 'main', sha: 'def456', state: 'present', stored_sha: null },
    merge_base_sha: 'aaa111',
    merge: { state: 'clean', head_contains_base: false, conflicts: null },
    branch_protection: { protected: true, blocked: true, blockers: 1, warnings: 0 },
    gates: [
      {
        gate: 'reviews',
        code: 'REQUIRED_APPROVALS_MISSING',
        result: 'FAIL',
        detail: 'need one more approval',
        observed: { approvals: 0, required: 1 },
      },
      {
        gate: 'status_checks',
        code: 'CHECKS_PENDING',
        result: 'UNKNOWN',
        detail: 'a check has not reported',
        observed: {},
      },
      {
        gate: 'signed_commits',
        code: 'COMMITS_UNSIGNED',
        result: 'WARN',
        detail: 'one commit is unsigned',
        observed: {},
      },
      { gate: 'state', code: 'PR_OPEN', result: 'PASS', detail: null, observed: {} },
      { gate: 'state', code: 'DRAFT_OK', result: 'NOT_APPLICABLE', detail: null, observed: {} },
    ],
    unavailable: [],
    required_checks: null,
    ready: false,
    ready_reason: ['REQUIRED_APPROVALS_MISSING'],
    actions: [
      {
        method: 'POST',
        path: '/repos/alice/demo/pulls/7/update-branch',
        effect: 'merge the base branch into the head branch',
        requires: 'expected_head_sha=abc123',
        if: ['MERGE_CONFLICTS', 'BASE_AHEAD'],
      },
    ],
    not_evaluated: ['merge_queue_position'],
    ...overrides,
  };
}

describe('PrReadiness.svelte', () => {
  beforeEach(() => {
    mergeReadiness.mockReset().mockResolvedValue(readiness());
    updateBranch.mockReset().mockResolvedValue({ status: 'updated' });
  });

  it('renders the verdict and the blocking reason', async () => {
    render(PrReadiness, { owner: 'alice', repo: 'demo', prNumber: 7 });

    expect(await screen.findByText('pulls.readiness.blocked')).toBeInTheDocument();
    // The code appears twice: in ready_reason and on the gate row.
    expect(screen.getAllByText('REQUIRED_APPROVALS_MISSING').length).toBeGreaterThan(0);
  });

  it('lists every gate, including the ones whose result is not a failure', async () => {
    render(PrReadiness, { owner: 'alice', repo: 'demo', prNumber: 7 });

    await screen.findByText('pulls.readiness.blocked');
    // All four results must survive the filter. A lowercase comparison dropped
    // every gate, which is what this test pins.
    for (const code of ['REQUIRED_APPROVALS_MISSING', 'CHECKS_PENDING', 'COMMITS_UNSIGNED', 'PR_OPEN']) {
      expect(screen.getAllByText(code).length).toBeGreaterThan(0);
    }
    expect(screen.getByText('need one more approval')).toBeInTheDocument();
    expect(screen.getByText('one commit is unsigned')).toBeInTheDocument();
  });

  it('offers Update branch when the server lists that action', async () => {
    render(PrReadiness, { owner: 'alice', repo: 'demo', prNumber: 7 });

    expect(await screen.findByText('pulls.readiness.update_branch')).toBeInTheDocument();
  });

  it('hides Update branch when the server does not offer it (fork pull request)', async () => {
    mergeReadiness.mockResolvedValue(readiness({ actions: [] }));
    render(PrReadiness, { owner: 'alice', repo: 'demo', prNumber: 7 });

    await screen.findByText('pulls.readiness.blocked');
    expect(screen.queryByText('pulls.readiness.update_branch')).not.toBeInTheDocument();
  });

  it('sends one request per strategy change and keeps the newest answer', async () => {
    // The second (slower) answer must win; the first must not overwrite it.
    let resolveFirst: (v: unknown) => void = () => {};
    mergeReadiness
      .mockImplementationOnce(
        () =>
          new Promise((resolve) => {
            resolveFirst = resolve;
          }),
      )
      .mockResolvedValueOnce(readiness({ strategy: 'squash', ready: true, ready_reason: [] }));

    render(PrReadiness, { owner: 'alice', repo: 'demo', prNumber: 7 });
    await waitFor(() => expect(mergeReadiness).toHaveBeenCalledTimes(1));

    const select = screen.getByLabelText('pulls.readiness.strategy') as HTMLSelectElement;
    await fireEvent.change(select, { target: { value: 'squash' } });

    // Switching strategy must not fire a second request from the <select>.
    await waitFor(() => expect(mergeReadiness).toHaveBeenCalledTimes(2));

    // The late first answer arrives after the second one: it must be ignored.
    resolveFirst(readiness({ strategy: 'merge', ready: false }));
    expect(await screen.findByText('pulls.readiness.ready')).toBeInTheDocument();
  });
});