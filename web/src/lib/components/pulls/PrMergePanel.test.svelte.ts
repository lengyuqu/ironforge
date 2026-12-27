import { beforeEach, describe, expect, it, vi } from 'vitest';
import { fireEvent, render, screen, waitFor } from '@testing-library/svelte';
import { tick } from 'svelte';
import type { PullRequest } from '$lib/types/entities';
import PrMergePanel from './PrMergePanel.svelte';

const { context, pulls } = vi.hoisted(() => ({
  context: vi.fn(),
  pulls: {
    mergeReadiness: vi.fn(),
    merge: vi.fn(),
    enableAutoMerge: vi.fn(),
    enqueueMerge: vi.fn(),
  },
}));
vi.mock('$lib/stores/repoContext.svelte', () => ({ getRepoContext: context }));
vi.mock('$lib/api/pulls', () => ({ pulls }));
vi.mock('$lib/i18n', () => ({ createT: () => (key: string) => key }));
vi.mock('$lib/components/toast.svelte', () => ({ toast: { error: vi.fn() } }));

const verdict = { ready: true, ready_reason: [], unavailable: [], gates: [] };
const policy = {
  default_merge_method: 'squash',
  allow_merge: false,
  allow_squash: true,
  allow_rebase: true,
};
function mount() {
  render(PrMergePanel, {
    owner: 'org', repo: 'repo', prNumber: 7, pr: { number: 7 } as PullRequest,
    mergeQueue: [], onChanged: vi.fn(),
  });
}
beforeEach(() => {
  vi.resetAllMocks();
  context.mockReturnValue({ repoInfo: { merge_policy: policy } });
  pulls.mergeReadiness.mockResolvedValue(verdict);
  pulls.enableAutoMerge.mockResolvedValue({ status: 'pending' });
});

describe('repository merge policy', () => {
  it.each([
    ['button', 'merge'],
    ['enable_auto', 'enableAutoMerge'],
    ['join_queue', 'enqueueMerge'],
  ] as const)('uses the policy default and shares the readiness selection with %s', async (button, action) => {
    mount();
    const [check, merge] = screen.getAllByRole('combobox') as HTMLSelectElement[];
    for (const select of [check, merge]) {
      expect(select.value).toBe('squash');
      expect(Array.from(select.options, option => option.value)).toEqual(['squash', 'rebase']);
    }
    expect(pulls.mergeReadiness).toHaveBeenCalledWith('org', 'repo', 7, 'squash');
    check.selectedIndex = 1;
    await fireEvent.change(check);
    expect(merge.value).toBe('rebase');
    expect(pulls.mergeReadiness).toHaveBeenCalledTimes(2);
    expect(pulls.mergeReadiness).toHaveBeenLastCalledWith('org', 'repo', 7, 'rebase');
    await fireEvent.click(screen.getByText('pulls.merge.' + button));
    expect(pulls[action]).toHaveBeenCalledWith('org', 'repo', 7, 'rebase');
  });

  it('does not let a late verdict overwrite the newly selected strategy', async () => {
    let resolveFirst!: (result: typeof verdict) => void;
    pulls.mergeReadiness.mockReturnValueOnce(new Promise(resolve => { resolveFirst = resolve; }));
    mount();
    const [check, merge] = screen.getAllByRole('combobox') as HTMLSelectElement[];
    merge.selectedIndex = 1;
    await fireEvent.change(merge);
    await screen.findByText('pulls.readiness.ready');
    expect(check.value).toBe('rebase');
    resolveFirst({ ...verdict, ready: false });
    await tick();
    expect(screen.queryByText('pulls.readiness.blocked')).toBeNull();
    expect(screen.getByText('pulls.readiness.ready')).toBeInTheDocument();
  });

  it('waits for policy and offers retry if the repository request failed', async () => {
    const refresh = vi.fn();
    context.mockReturnValue({ repoInfo: null, repoInfoFailed: true, refresh });
    mount();
    expect(screen.queryByRole('combobox')).toBeNull();
    expect(pulls.mergeReadiness).not.toHaveBeenCalled();
    await fireEvent.click(screen.getByText('common.retry'));
    expect(refresh).toHaveBeenCalledOnce();
  });

  it('keeps all strategies on a server without policy support', async () => {
    context.mockReturnValue({ repoInfo: {} });
    mount();
    await waitFor(() => expect(pulls.mergeReadiness).toHaveBeenCalledWith('org', 'repo', 7, 'merge'));
    expect(screen.getAllByRole('option')).toHaveLength(6);
  });
});
