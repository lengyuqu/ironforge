import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen } from '@testing-library/svelte';

vi.mock('$lib/i18n', () => {
  const t = (key: string, params?: Record<string, unknown>) =>
    params && typeof params === 'object' ? `${key} ${JSON.stringify(params)}` : key;
  return { createT: () => t, t, formatDate: (iso: string) => `fmt(${iso})` };
});

import PrReadiness from './PrReadiness.svelte';

vi.mock('$lib/api/pulls', () => ({
  pulls: {
    mergeReadiness: vi.fn().mockResolvedValue({
      number: 7,
      as_of: '2026-12-20T00:00:00Z',
      consistency: 'live',
      strategy: 'merge',
      state: 'open',
      head: { ref: 'feature', sha: 'abc123', state: 'present', stored_sha: 'abc123' },
      base: { ref: 'main', sha: 'def456', state: 'present', stored_sha: null },
      merge: { state: 'clean', head_contains_base: false },
      branch_protection: { protected: true, blocked: true, blockers: 1, warnings: 0 },
      gates: [
        { gate: 'reviews', code: 'REQUIRED_APPROVALS_MISSING', result: 'fail', detail: 'need one more' },
        { gate: 'state', code: 'PR_OPEN', result: 'pass' },
      ],
      unavailable: [],
      required_checks: null,
      ready: false,
      ready_reason: ['REQUIRED_APPROVALS_MISSING'],
      actions: [],
      not_evaluated: [],
    }),
    updateBranch: vi.fn(),
  },
}));

describe('PrReadiness.svelte', () => {


  it('reports the verdict, the blocking reason and offers Update branch', async () => {
    render(PrReadiness, { owner: 'alice', repo: 'demo', prNumber: 7 });

    expect(await screen.findByText('pulls.readiness.blocked')).toBeInTheDocument();
    // The code appears twice: once in the reason list, once on the gate row.
    expect(screen.getAllByText('REQUIRED_APPROVALS_MISSING').length).toBeGreaterThan(0);
    expect(screen.getByText('need one more')).toBeInTheDocument();
    // The base moved on and the PR is open: updating the branch is offered.
    expect(await screen.findByText('pulls.readiness.update_branch')).toBeInTheDocument();
  });
});
