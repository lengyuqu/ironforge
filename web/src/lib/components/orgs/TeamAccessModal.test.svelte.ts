import { fireEvent, render, screen, waitFor } from '@testing-library/svelte';
import { expect, it, vi } from 'vitest';
import TeamAccessModal from './TeamAccessModal.svelte';

const { listRepos, setRepositories } = vi.hoisted(() => ({
  listRepos: vi.fn(),
  setRepositories: vi.fn(),
}));

vi.mock('$lib/api/client.svelte', () => ({
  orgs: {
    listTeamMembers: vi.fn().mockResolvedValue([]),
    listTeamRepositories: vi.fn().mockResolvedValue({ repo_ids: [16] }),
    setTeamRepositories: setRepositories,
  },
  repos: { list: listRepos },
}));

vi.mock('$lib/i18n', () => ({
  createT: () => (key: string) => key,
}));

it('preserves repository selections across pages', async () => {
  listRepos.mockImplementation(async (_owner: string, page: number) => ({
    data: page === 1
      ? Array.from({ length: 15 }, (_, index) => ({ id: index + 1, name: `repo-${index + 1}` }))
      : [{ id: 16, name: 'repo-16' }],
    pagination: { total: 16 },
  }));
  setRepositories.mockResolvedValue({ repo_ids: [16, 1] });
  render(TeamAccessModal, {
    org: 'demo',
    team: { id: 7, org_id: 1, name: 'Writers', permission: 'write', description: null, created_at: '', updated_at: '' },
    members: [],
    onClose: vi.fn(),
  });

  await fireEvent.click(await screen.findByRole('checkbox', { name: 'repo-1' }));
  await fireEvent.click(screen.getByRole('button', { name: 'common.next_page' }));
  expect(await screen.findByRole('checkbox', { name: 'repo-16' })).toBeChecked();
  await fireEvent.click(screen.getByRole('button', { name: 'orgs.save_repository_scope' }));

  await waitFor(() => expect(setRepositories).toHaveBeenCalledWith('demo', 7, [16, 1]));
});
