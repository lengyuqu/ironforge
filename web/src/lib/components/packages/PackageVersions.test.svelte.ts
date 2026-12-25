import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen } from '@testing-library/svelte';

vi.mock('$lib/components/toast.svelte', () => ({ toast: { success: vi.fn(), error: vi.fn() } }));
vi.mock('$lib/i18n', () => {
  const t = (key: string) => key;
  return { createT: () => t, t, formatDate: (iso: string) => iso };
});

const yank = vi.hoisted(() => vi.fn());
vi.mock('$lib/api/client.svelte', () => ({
  packages: {
    yank: (...a: unknown[]) => yank(...a),
    delete: vi.fn(),
    downloadUrl: () => '#',
  },
}));

import PackageVersions from './PackageVersions.svelte';

function version(overrides: Record<string, unknown> = {}) {
  return {
    id: 1,
    version: '1.0.0',
    semver: '1.0.0',
    metadata: null,
    size: 1024,
    sha256: null,
    is_yanked: false,
    download_count: 0,
    files: [],
    created_at: '2026-12-01T00:00:00Z',
    ...overrides,
  };
}

function mount(props: Record<string, unknown> = {}) {
  render(PackageVersions, {
    owner: 'alice',
    repo: 'demo',
    format: 'cargo',
    name: 'demo-pkg',
    packageName: 'demo-pkg',
    versions: [version()],
    onRefresh: vi.fn(),
    ...props,
  });
}

describe('PackageVersions.svelte withdrawal', () => {
  beforeEach(() => yank.mockReset().mockResolvedValue({ yanked: true }));

  it('offers withdrawal when the server declares the capability', () => {
    mount({ canYank: true });
    expect(screen.getByText('packages.yank')).toBeInTheDocument();
  });

  it('hides withdrawal for a type the server says cannot withdraw', () => {
    mount({ canYank: false });
    expect(screen.queryByText('packages.yank')).not.toBeInTheDocument();
    expect(screen.queryByText('packages.unyank')).not.toBeInTheDocument();
  });

  it('offers restore for an already withdrawn version', () => {
    mount({ canYank: true, versions: [version({ is_yanked: true })] });
    expect(screen.getByText('packages.unyank')).toBeInTheDocument();
    expect(screen.getByText('packages.yanked')).toBeInTheDocument();
  });
});