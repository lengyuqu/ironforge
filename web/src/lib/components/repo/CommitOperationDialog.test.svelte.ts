import { fireEvent, render, screen, waitFor } from '@testing-library/svelte';
import { beforeEach, describe, it, expect, vi } from 'vitest';
import { ApiError } from '$lib/api/_base.svelte';
import CommitOperationDialog from './CommitOperationDialog.svelte';

const api = vi.hoisted(() => ({ branches: vi.fn(), log: vi.fn(), commitOperation: vi.fn() }));
vi.mock('$lib/api/repos', () => ({ repos: api }));

const source = 'a'.repeat(40);
const tip = 'b'.repeat(40);
const advancedTip = 'c'.repeat(40);
const branch = 'release/v1+qa';

beforeEach(() => {
  api.branches.mockReset().mockResolvedValue([{ name: branch }]);
  api.log.mockReset().mockResolvedValue({ commit_sha: tip });
  api.commitOperation.mockReset();
});

async function selectBranch() {
  await screen.findByRole('option', { name: branch });
  await fireEvent.change(screen.getByRole('combobox', { name: 'Target branch' }), { target: { value: branch } });
}

describe('CommitOperationDialog', () => {
  it('uses the selected parent and creates exactly the edit that was previewed', async () => {
    const done = vi.fn();
    const result = { dry_run: false, branch, commit_sha: 'd'.repeat(40) };
    api.commitOperation.mockResolvedValueOnce({ dry_run: true }).mockResolvedValueOnce(result);
    render(CommitOperationDialog, {
      owner: 'alice', repo: 'forge', sha: source, parents: ['e'.repeat(40), 'f'.repeat(40)],
      operation: 'revert', onClose: vi.fn(), onComplete: done,
    });

    await selectBranch();
    const preview = screen.getByRole('button', { name: 'Preview changes' });
    const create = screen.getByRole('button', { name: 'Create commit' });
    expect(preview).toBeDisabled();
    expect(create).toBeDisabled();
    await fireEvent.change(screen.getByRole('combobox', { name: 'Mainline parent' }), { target: { value: '2' } });
    const message = screen.getByRole('textbox', { name: 'Commit message (optional)' });
    await fireEvent.input(message, { target: { value: 'Undo the release' } });
    await fireEvent.click(preview);
    await waitFor(() => expect(create).toBeEnabled());
    const input = { branch, expected_sha: tip, mainline: 2, message: 'Undo the release' };
    expect(api.log).toHaveBeenCalledWith('alice', 'forge', `refs/heads/${branch}`, undefined,
      { limit: 0, cache: 'no-store', signal: expect.any(AbortSignal) });
    expect(api.commitOperation).toHaveBeenLastCalledWith('alice', 'forge', source, 'revert',
      { ...input, dry_run: true }, expect.anything());
    expect(done).not.toHaveBeenCalled();
    await fireEvent.click(create);
    await waitFor(() => expect(done).toHaveBeenCalledExactlyOnceWith(result));
    expect(api.commitOperation).toHaveBeenLastCalledWith('alice', 'forge', source, 'revert',
      { ...input, dry_run: false }, expect.anything());
  });

  it('clears a stale preview and requires another before retrying', async () => {
    const done = vi.fn();
    api.log.mockResolvedValueOnce({ commit_sha: tip }).mockResolvedValueOnce({ commit_sha: advancedTip });
    api.commitOperation.mockResolvedValueOnce({ dry_run: true })
      .mockRejectedValueOnce(new ApiError('stale', 409, 'CONFLICT', {}, 'REF_ADVANCED'))
      .mockResolvedValueOnce({ dry_run: true });
    render(CommitOperationDialog, {
      owner: 'alice', repo: 'forge', sha: source, parents: [tip],
      operation: 'cherry-pick', onClose: vi.fn(), onComplete: done,
    });

    await selectBranch();
    const preview = screen.getByRole('button', { name: 'Preview changes' });
    const create = screen.getByRole('button', { name: 'Create commit' });
    await fireEvent.click(preview);
    await waitFor(() => expect(create).toBeEnabled());
    await fireEvent.click(create);
    await screen.findByText(/target branch moved/);
    expect(create).toBeDisabled();
    expect(api.commitOperation).toHaveBeenCalledTimes(2);
    expect(done).not.toHaveBeenCalled();
    await fireEvent.click(preview);
    await waitFor(() => expect(create).toBeEnabled());
    expect(api.commitOperation.mock.lastCall?.[4]).toMatchObject({ expected_sha: advancedTip, dry_run: true });
    await fireEvent.input(screen.getByRole('textbox', { name: 'Commit message (optional)' }),
      { target: { value: 'New message' } });
    expect(create).toBeDisabled();
  });
});
