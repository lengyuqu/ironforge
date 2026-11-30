import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, fireEvent, waitFor } from '@testing-library/svelte';
import { tick } from 'svelte';
import type { SearchResult } from '$lib/api/search';

const searchMock = vi.hoisted(() => vi.fn());
const gotoMock = vi.hoisted(() => vi.fn());

let currentUrl = $state(new URL('http://localhost/search'));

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
  search: { search: (...a: unknown[]) => searchMock(...a) },
}));
vi.mock('$lib/i18n', () => {
  const t = (key: string, fallbackOrParams?: string | Record<string, unknown>) =>
    typeof fallbackOrParams === 'string'
      ? fallbackOrParams
      : fallbackOrParams && typeof fallbackOrParams === 'object'
        ? `${key} ${JSON.stringify(fallbackOrParams)}`
        : key;
  return { createT: () => t, t };
});

import Page from './+page.svelte';

function makeResult(name: string): SearchResult {
  return {
    result_type: 'repo',
    id: 1,
    title: name,
    excerpt: `${name} match`,
    repo_owner: 'alice',
    repo_name: name,
  };
}

describe('/search/+page.svelte', () => {
  beforeEach(() => {
    currentUrl = new URL('http://localhost/search');
    searchMock.mockReset();
    gotoMock.mockReset();
  });

  it('reads q, type, and page from URL and normalizes malformed ?page=', async () => {
    currentUrl = new URL('http://localhost/search?q=rust&type=repos&page=2');
    searchMock.mockResolvedValue({
      results: [makeResult('forge-core')],
      total: 1,
      page: 2,
      per_page: 20,
    });

    render(Page);

    await waitFor(() =>
      expect(searchMock).toHaveBeenCalledWith(
        'rust',
        'repos',
        2,
        20,
        expect.objectContaining({ signal: expect.any(AbortSignal) }),
      ),
    );
    expect(await screen.findByText('alice/forge-core')).toBeInTheDocument();

    // Malformed page param falls back cleanly to page 1.
    currentUrl = new URL('http://localhost/search?q=git&page=notanumber');
    await tick();
    await waitFor(() =>
      expect(searchMock).toHaveBeenCalledWith(
        'git',
        'all',
        1,
        20,
        expect.objectContaining({ signal: expect.any(AbortSignal) }),
      ),
    );
  });

  it('navigates via goto when submitting a search query', async () => {
    render(Page);

    const input = document.querySelector('.search-input') as HTMLInputElement;
    await fireEvent.input(input, { target: { value: '  svelte runes  ' } });
    await fireEvent.click(screen.getByRole('button', { name: 'search.search_button' }));

    expect(gotoMock).toHaveBeenCalledWith('/search?q=svelte%20runes&type=all');
  });

  it('aborts in-flight search signals when superseded by a new query or cleared', async () => {
    let resolveFirst!: (val: unknown) => void;
    let resolveSecond!: (val: unknown) => void;

    currentUrl = new URL('http://localhost/search?q=rust');
    searchMock
      .mockImplementationOnce(() => new Promise((r) => { resolveFirst = r; }))
      .mockImplementationOnce(() => new Promise((r) => { resolveSecond = r; }));

    render(Page);
    await waitFor(() => expect(searchMock).toHaveBeenCalledTimes(1));
    const firstSignal = (searchMock.mock.calls[0][4] as { signal: AbortSignal }).signal;
    expect(firstSignal.aborted).toBe(false);

    // Switching query aborts the first request and ignores late stale data.
    currentUrl = new URL('http://localhost/search?q=go');
    await tick();
    await waitFor(() => expect(searchMock).toHaveBeenCalledTimes(2));
    expect(firstSignal.aborted).toBe(true);

    const secondSignal = (searchMock.mock.calls[1][4] as { signal: AbortSignal }).signal;
    expect(secondSignal.aborted).toBe(false);

    // Clearing the query aborts the second active request immediately.
    currentUrl = new URL('http://localhost/search');
    await tick();
    expect(secondSignal.aborted).toBe(true);

    resolveSecond({ results: [makeResult('go-repo')], total: 1, page: 1, per_page: 20 });
    resolveFirst({ results: [makeResult('stale-rust')], total: 1, page: 1, per_page: 20 });
    await tick();
    expect(screen.queryByText(/stale-rust/)).toBeNull();
    expect(screen.queryByText('common.loading')).toBeNull();
    expect(screen.getByText('search.placeholder')).toBeInTheDocument();
  });
});
