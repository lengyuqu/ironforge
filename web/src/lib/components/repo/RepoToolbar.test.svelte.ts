import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, fireEvent, waitFor } from '@testing-library/svelte';

vi.mock('$lib/i18n', () => ({
  createT: () => (key: string, fallbackOrParams?: string | Record<string, unknown>) =>
    typeof fallbackOrParams === 'string' ? fallbackOrParams : key,
}));

import RepoToolbar from './RepoToolbar.svelte';
import type { Branch } from '$lib/types/entities';

const branches: Branch[] = [
  { name: 'main', is_default: true },
  { name: 'feature', is_default: false },
];

const baseProps = {
  owner: 'alice',
  repo: 'demo',
  ref: 'main',
  path: '',
  branches,
  currentRefLabel: 'main',
  onSelectBranch: () => {},
};

describe('RepoToolbar.svelte', () => {
  beforeEach(() => {});

  it('renders the branch trigger, new-file link and repo breadcrumb', () => {
    render(RepoToolbar, { ...baseProps });

    expect(screen.getByLabelText('repo.select_branch')).toBeInTheDocument();
    const newFile = screen.getByText((c) => c.includes('repo.new_file')).closest('a') as HTMLAnchorElement;
    expect(newFile.getAttribute('href')).toContain('/alice/demo/new');
    const crumb = screen.getByText('demo').closest('a') as HTMLAnchorElement;
    expect(crumb.getAttribute('href')).toContain('/alice/demo');
  });

  it('preserves the selected branch and directory in the new-file link', () => {
    render(RepoToolbar, { ...baseProps, ref: 'feature/ui', currentRefLabel: 'feature/ui', path: 'src/lib' });
    const newFile = screen.getByRole('link', { name: /repo.new_file/ });
    const destination = new URL(newFile.getAttribute('href')!, 'http://localhost');
    expect(destination.searchParams.get('ref')).toBe('feature/ui');
    expect(destination.searchParams.get('path')).toBe('src/lib/');
  });

  it('preserves the default branch when the browser is using its implicit ref', () => {
    render(RepoToolbar, { ...baseProps, ref: '', currentRefLabel: 'trunk' });
    const newFile = screen.getByRole('link', { name: /repo.new_file/ });
    expect(newFile).toHaveAttribute('href', '/alice/demo/new?ref=trunk');
  });

  it('selects a branch through the dropdown and reports it via onSelectBranch', async () => {
    const onSelectBranch = vi.fn();
    render(RepoToolbar, { ...baseProps, onSelectBranch });

    await fireEvent.click(screen.getByLabelText('repo.select_branch'));
    const item = screen.getByText('feature') as HTMLButtonElement;
    expect(item.className).toContain('dropdown-item');
    await fireEvent.click(item);

    await waitFor(() => expect(onSelectBranch).toHaveBeenCalledWith('refs/heads/feature'));
  });

  it('marks the current ref as active in the branch dropdown', async () => {
    render(RepoToolbar, { ...baseProps });

    await fireEvent.click(screen.getByLabelText('repo.select_branch'));
    const active = document.querySelector('.dropdown-item.active');
    expect(active?.textContent).toContain('main');
    expect(active?.textContent).toContain('repo.browser.default_branch');
  });

  it('filters tags and opens an explicit tag reference', async () => {
    const onSelectBranch = vi.fn();
    const tags = [{ name: 'v1.0.0' }, { name: 'v2.0.0' }];
    render(RepoToolbar, { ...baseProps, tags, onSelectBranch });
    await fireEvent.click(screen.getByLabelText('repo.select_branch'));
    await fireEvent.input(screen.getByRole('searchbox'), { target: { value: 'v2' } });
    expect(screen.queryByRole('button', { name: 'v1.0.0' })).not.toBeInTheDocument();
    await fireEvent.click(screen.getByRole('button', { name: 'v2.0.0' }));
    expect(onSelectBranch).toHaveBeenCalledWith('refs/tags/v2.0.0');
  });

  it('splits a nested path into breadcrumb parts', () => {
    render(RepoToolbar, { ...baseProps, path: 'src/lib' });

    expect(screen.getByText('src')).toBeInTheDocument();
    expect(screen.getByText('lib')).toBeInTheDocument();
  });
});
