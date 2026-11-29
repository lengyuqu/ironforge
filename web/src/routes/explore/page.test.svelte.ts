import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, fireEvent, waitFor } from '@testing-library/svelte';
import { tick } from 'svelte';
import type { ExploreRepo } from '$lib/types/entities';

const exploreMock = vi.hoisted(() => vi.fn());
const gotoMock = vi.hoisted(() => vi.fn());

let currentUrl = $state(new URL('http://localhost/explore'));

vi.mock('$app/state', () => ({
  page: {
    get url() {
      return currentUrl;
    },
    params: {},
  },
}));
vi.mock('$app/navigation', () => ({ goto: (...a: unknown[]) => gotoMock(...a) }));
vi.mock('$lib/api/client.svelte', () => ({
  repos: { explore: (...a: unknown[]) => exploreMock(...a) },
}));
vi.mock('$lib/i18n', () => {
  const t = (key: string, params?: Record<string, unknown>) =>
    params && typeof params === 'object' ? `${key} ${JSON.stringify(params)}` : key;
  return {
    createT: () => t,
    t,
    formatDate: (iso: string) => `fmt(${iso})`,
  };
});

import Page from './+page.svelte';

function makeRepo(name: string): ExploreRepo {
  return {
    id: 1,
    owner_id: 7,
    name,
    owner_name: 'alice',
    description: `${name} desc`,
    stars_count: 3,
    forks_count: 1,
    updated_at: '2026-11-27T00:00:00Z',
  };
}

describe('/explore/+page.svelte', () => {
  beforeEach(() => {
    currentUrl = new URL('http://localhost/explore');
    exploreMock.mockReset();
    gotoMock.mockReset();
  });

  it('reads page from URL and navigates via URL query on pagination clicks', async () => {
    currentUrl = new URL('http://localhost/explore?page=2');
    exploreMock.mockResolvedValue({
      data: [makeRepo('alpha')],
      pagination: { total: 50, page: 2, per_page: 24, total_pages: 3 },
    });

    render(Page);

    await waitFor(() =>
      expect(exploreMock).toHaveBeenCalledWith(
        2,
        24,
        expect.objectContaining({ signal: expect.any(AbortSignal) }),
      ),
    );
    expect(await screen.findByText('alice/alpha')).toBeInTheDocument();
    expect(screen.getByText('2 / 3')).toBeInTheDocument();

    await fireEvent.click(screen.getByRole('button', { name: /explore\.next/ }));
    expect(gotoMock).toHaveBeenCalledWith('/explore?page=3', { keepFocus: true });

    await fireEvent.click(screen.getByRole('button', { name: /explore\.prev/ }));
    expect(gotoMock).toHaveBeenCalledWith('/explore', { keepFocus: true });
  });

  it('redirects back to /explore when an out-of-range page returns empty data', async () => {
    currentUrl = new URL('http://localhost/explore?page=4');
    exploreMock.mockResolvedValue({
      data: [],
      pagination: { total: 5, page: 4, per_page: 24, total_pages: 1 },
    });

    render(Page);

    await waitFor(() =>
      expect(gotoMock).toHaveBeenCalledWith('/explore', {
        replaceState: true,
        keepFocus: true,
        noScroll: true,
      }),
    );
  });

  it('aborts the superseded request signal and discards late stale responses on page switch', async () => {
    let resolveFirst!: (val: unknown) => void;
    let resolveSecond!: (val: unknown) => void;

    exploreMock
      .mockImplementationOnce(() => new Promise((r) => { resolveFirst = r; }))
      .mockImplementationOnce(() => new Promise((r) => { resolveSecond = r; }));

    render(Page);
    await waitFor(() => expect(exploreMock).toHaveBeenCalledTimes(1));
    const firstSignal = (exploreMock.mock.calls[0][2] as { signal: AbortSignal }).signal;
    expect(firstSignal.aborted).toBe(false);

    currentUrl = new URL('http://localhost/explore?page=2');
    await tick();
    await waitFor(() => expect(exploreMock).toHaveBeenCalledTimes(2));
    expect(firstSignal.aborted).toBe(true);

    resolveSecond({
      data: [makeRepo('fresh-repo')],
      pagination: { total: 30, page: 2, per_page: 24, total_pages: 2 },
    });
    expect(await screen.findByText('alice/fresh-repo')).toBeInTheDocument();

    resolveFirst({
      data: [makeRepo('stale-repo')],
      pagination: { total: 30, page: 1, per_page: 24, total_pages: 2 },
    });
    await tick();
    expect(screen.getByText('alice/fresh-repo')).toBeInTheDocument();
    expect(screen.queryByText('alice/stale-repo')).toBeNull();
  });
});
