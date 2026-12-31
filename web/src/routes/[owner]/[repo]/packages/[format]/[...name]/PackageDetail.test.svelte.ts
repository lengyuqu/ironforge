import { beforeEach, describe, expect, it, vi } from 'vitest';
import { render, screen } from '@testing-library/svelte';
import PackageDetail from './+page.svelte';

const mocks = vi.hoisted(() => ({
  registries: vi.fn(),
  repoInfo: { viewer_can_write: false },
  loggedIn: false,
}));

vi.mock('$app/state', () => ({
  page: {
    params: { owner: 'alice', repo: 'demo', format: 'cargo', name: 'demo-crate' },
    url: new URL('https://forge.example/alice/demo/packages/cargo/demo-crate'),
  },
}));
vi.mock('$lib/api/client.svelte', () => ({
  packages: {
    get: vi.fn().mockResolvedValue({ name: 'demo-crate', download_count: 0 }),
    getVersions: vi.fn().mockResolvedValue({ versions: [{ id: 1, version: '1.0.0' }] }),
    registries: mocks.registries,
  },
}));
vi.mock('$lib/stores/auth.svelte', () => ({ isLoggedIn: () => mocks.loggedIn }));
vi.mock('$lib/stores/repoContext.svelte', () => ({
  getRepoContext: () => ({ repoInfo: mocks.repoInfo }),
}));
vi.mock('$lib/i18n', () => ({ createT: () => (key: string) => key }));

describe('package detail actions', () => {
  beforeEach(() => {
    mocks.registries.mockReset();
  });

  it.each([
    { loggedIn: false, write: false, yank: true, showDelete: false, showYank: false },
    { loggedIn: true, write: false, yank: true, showDelete: false, showYank: false },
    { loggedIn: true, write: true, yank: false, showDelete: true, showYank: false },
    { loggedIn: true, write: true, yank: true, showDelete: true, showYank: true },
  ])('uses the viewer permissions and registry capability (%j)', async ({ loggedIn, write, yank, showDelete, showYank }) => {
    mocks.loggedIn = loggedIn;
    mocks.repoInfo.viewer_can_write = write;
    mocks.registries.mockResolvedValue({ registries: [{ package_type: 'cargo', capabilities: { yank } }] });

    render(PackageDetail);
    expect(await screen.findByRole('link', { name: 'v1.0.0' })).toBeInTheDocument();
    expect(mocks.registries).toHaveBeenCalledExactlyOnceWith('alice', 'demo');
    expect(Boolean(screen.queryByRole('button', { name: 'common.delete' }))).toBe(showDelete);
    expect(Boolean(screen.queryByRole('button', { name: 'packages.yank' }))).toBe(showYank);
  });
});
