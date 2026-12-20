import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, waitFor } from '@testing-library/svelte';

const discoverSkills = vi.hoisted(() => vi.fn());
const discoverMcp = vi.hoisted(() => vi.fn());

let currentUrl = $state(new URL('http://localhost/registry'));

vi.mock('$app/state', () => ({
  page: {
    get url() {
      return currentUrl;
    },
    params: {},
  },
}));
vi.mock('$app/navigation', () => ({ goto: vi.fn() }));
vi.mock('$lib/api/registries', () => ({
  skillRegistry: { discover: (...a: unknown[]) => discoverSkills(...a) },
  mcpRegistry: { discover: (...a: unknown[]) => discoverMcp(...a) },
}));
vi.mock('$lib/i18n', () => {
  const t = (key: string, params?: Record<string, unknown>) =>
    params && typeof params === 'object' ? `${key} ${JSON.stringify(params)}` : key;
  return { createT: () => t, t, formatDate: (iso: string) => `fmt(${iso})` };
});

import Page from './+page.svelte';

function entry(name: string) {
  return {
    owner: 'alice',
    repo: 'tools',
    name,
    description: `${name} description`,
    latest_version: '1.0.0',
    content_digest: 'sha256:abc',
    publisher: { kind: 'human', username: 'alice' },
    updated_at: '2026-12-01T00:00:00Z',
    origin: 'user_content',
  };
}

describe('/registry/+page.svelte', () => {
  beforeEach(() => {
    currentUrl = new URL('http://localhost/registry');
    discoverSkills.mockReset();
    discoverMcp.mockReset();
  });

  it('lists published skills by default', async () => {
    discoverSkills.mockResolvedValue({ entries: [entry('reviewer')], next_cursor: null });

    render(Page);

    await waitFor(() => expect(discoverSkills).toHaveBeenCalled());
    expect(await screen.findByText('reviewer')).toBeInTheDocument();
    expect(screen.getByText('reviewer description')).toBeInTheDocument();
  });

  it('queries MCP servers when the URL selects that kind', async () => {
    currentUrl = new URL('http://localhost/registry?kind=mcp');
    discoverMcp.mockResolvedValue({ entries: [entry('io.alice/forge')], next_cursor: null });

    render(Page);

    await waitFor(() => expect(discoverMcp).toHaveBeenCalled());
    expect(discoverSkills).not.toHaveBeenCalled();
    expect(await screen.findByText('io.alice/forge')).toBeInTheDocument();
  });

  it('shows the empty state when nothing is published', async () => {
    discoverSkills.mockResolvedValue({ entries: [], next_cursor: null });

    render(Page);

    expect(await screen.findByText('registry.empty')).toBeInTheDocument();
  });
});