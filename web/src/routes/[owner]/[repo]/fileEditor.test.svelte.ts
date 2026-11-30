import { fireEvent, render, screen, waitFor } from '@testing-library/svelte';
import { beforeEach, expect, it, vi } from 'vitest';

const repos = vi.hoisted(() => ({
  get: vi.fn(),
  blob: vi.fn(),
  saveContent: vi.fn(),
}));
const goto = vi.hoisted(() => vi.fn());

let url = $state(new URL('http://localhost/alice/demo/new'));
vi.mock('$app/state', () => ({
  page: {
    get url() { return url; },
    params: { owner: 'alice', repo: 'demo', path: 'src/lib/settings.txt' },
  },
}));
vi.mock('$app/navigation', () => ({ goto, beforeNavigate: vi.fn() }));
vi.mock('$lib/api/client.svelte', () => ({ repos }));
vi.mock('$lib/stores/auth.svelte', () => ({
  isAuthReady: () => true,
  isLoggedIn: () => true,
}));
vi.mock('$lib/i18n', () => ({
  createT: () => (key: string) => key,
}));

import NewFilePage from './new/+page.svelte';
import EditFilePage from './edit/[...path]/+page.svelte';

beforeEach(() => {
  repos.get.mockReset().mockResolvedValue({ default_branch: 'trunk' });
  repos.blob.mockReset().mockResolvedValue({ content: 'old', size: 3, sha: 'old-sha' });
  repos.saveContent.mockReset().mockResolvedValue({});
  goto.mockReset().mockResolvedValue(undefined);
});

it('creates a file on the selected branch and keeps the current directory on cancel', async () => {
  url = new URL('http://localhost/alice/demo/new?ref=feature%2Fui&path=src%2Flib%2F');
  render(NewFilePage);

  const filePath = await screen.findByLabelText('repo.editor.path');
  expect(filePath).toHaveValue('src/lib/');
  expect(screen.getByLabelText('repo.editor.branch')).toHaveValue('feature/ui');
  expect(screen.getAllByRole('link', { name: 'common.cancel' })[0])
    .toHaveAttribute('href', '/alice/demo?ref=feature%2Fui&path=src%2Flib');
  expect(repos.get).not.toHaveBeenCalled();

  await fireEvent.input(filePath, { target: { value: 'src/lib/settings.txt' } });
  await fireEvent.input(screen.getByPlaceholderText('repo.editor.content_placeholder'), { target: { value: 'new' } });
  await fireEvent.click(screen.getByRole('button', { name: 'repo.editor.create_file' }));
  expect(repos.saveContent).toHaveBeenCalledWith('alice', 'demo', 'src/lib/settings.txt', expect.objectContaining({
    content: 'new',
    branch: 'feature/ui',
  }));
  await waitFor(() => expect(goto).toHaveBeenCalledWith('/alice/demo/blob/src/lib/settings.txt?ref=feature%2Fui'));
});

it('resolves the repository default branch for a direct new-file URL', async () => {
  url = new URL('http://localhost/alice/demo/new');
  render(NewFilePage);

  expect(await screen.findByLabelText('repo.editor.branch')).toHaveValue('trunk');
  expect(repos.get).toHaveBeenCalledWith('alice', 'demo');
});

it('loads and saves a file from the default branch when its edit URL omits a ref', async () => {
  url = new URL('http://localhost/alice/demo/edit/src/lib/settings.txt');
  render(EditFilePage);

  const branch = await screen.findByLabelText('repo.editor.branch');
  expect(branch).toHaveValue('trunk');
  expect(repos.blob).toHaveBeenCalledWith('alice', 'demo', 'src/lib/settings.txt', 'trunk');
  await fireEvent.input(screen.getByPlaceholderText('repo.editor.content_placeholder'), { target: { value: 'changed' } });
  await fireEvent.click(screen.getByRole('button', { name: 'repo.editor.save_changes' }));

  expect(repos.saveContent).toHaveBeenCalledWith('alice', 'demo', 'src/lib/settings.txt', expect.objectContaining({
    content: 'changed',
    branch: 'trunk',
    sha: 'old-sha',
  }));
  await waitFor(() => expect(goto).toHaveBeenCalledWith('/alice/demo/blob/src/lib/settings.txt?ref=trunk'));
});
