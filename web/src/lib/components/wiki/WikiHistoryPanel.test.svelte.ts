import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';

// The app's confirm/prompt dialogs are promise-based UI; route them through the
// stubbed window.confirm / window.prompt so tests keep driving the answer.
vi.mock('$lib/components/confirm.svelte', () => ({
  confirmDialog: async (o: { message: string }) => globalThis.confirm(o.message),
  promptDialog: async (o: { message: string }) => globalThis.prompt(o.message),
}));
import { act, render, screen, fireEvent, waitFor } from '@testing-library/svelte';

vi.mock('$lib/i18n', () => ({
  createT: () => (key: string, fallbackOrParams?: string | Record<string, unknown>) =>
    typeof fallbackOrParams === 'string' ? fallbackOrParams : key,
  formatDate: (iso: string) => `fmt(${iso})`,
}));

const wikiHistory = vi.fn();
const wikiRevision = vi.fn();
const wikiUpdate = vi.fn();
vi.mock('$lib/api/client.svelte', () => ({
  wiki: {
    listRevisionSummaries: (...a: unknown[]) => wikiHistory(...a),
    getRevision: (...a: unknown[]) => wikiRevision(...a),
    update: (...a: unknown[]) => wikiUpdate(...a),
  },
}));

const toastSuccess = vi.fn();
const toastError = vi.fn();
vi.mock('$lib/components/toast.svelte', () => ({
  toast: {
    success: (...a: unknown[]) => toastSuccess(...a),
    error: (...a: unknown[]) => toastError(...a),
  },
}));

import WikiHistoryPanel from './WikiHistoryPanel.svelte';
import type { WikiRevision, WikiRevisionSummary } from '$lib/types/entities';

const rev: WikiRevision = {
  id: 7,
  version: 3,
  message: 'fix typo',
  content: '# v3 content',
  created_at: '2026-09-01T00:00:00Z',
} as unknown as WikiRevision;

const summary: WikiRevisionSummary = {
  id: rev.id,
  version: rev.version,
  message: rev.message,
  author_id: null,
  created_at: rev.created_at,
};

function history(data: WikiRevisionSummary[]) {
  return { data, pagination: { total: data.length, total_pages: 1 } };
}

describe('WikiHistoryPanel.svelte', () => {
  let confirmMock: ReturnType<typeof vi.fn>;

  beforeEach(() => {
    confirmMock = vi.fn(() => true);
    vi.stubGlobal('confirm', confirmMock);
    wikiHistory.mockReset().mockResolvedValue(history([summary]));
    wikiRevision.mockReset();
    wikiUpdate.mockReset();
    toastSuccess.mockClear();
    toastError.mockClear();
  });

  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it('loads and renders the revision list', async () => {
    render(WikiHistoryPanel, {
      owner: 'alice',
      repo: 'demo',
      title: 'Home',
      currentVersion: '1:2',
      onRestored: () => {},
    });

    await waitFor(() =>
      expect(wikiHistory).toHaveBeenCalledWith('alice', 'demo', 'Home', 1, 10, expect.objectContaining({ signal: expect.any(AbortSignal) })),
    );
    expect(await screen.findByText('v3')).toBeInTheDocument();
    expect(screen.getByText('fix typo')).toBeInTheDocument();
    expect(screen.getByText('fmt(2026-09-01T00:00:00Z)')).toBeInTheDocument();
  });

  it('shows the empty state when the page has no revisions', async () => {
    wikiHistory.mockResolvedValue(history([]));
    render(WikiHistoryPanel, {
      owner: 'alice',
      repo: 'demo',
      title: 'Home',
      currentVersion: '1:2',
      onRestored: () => {},
    });

    expect(
      await screen.findByText('wiki.no_revisions_hint')
    ).toBeInTheDocument();
  });

  it('expands a revision with its full content fetched via the API', async () => {
    wikiRevision.mockResolvedValue({ ...rev, content: '# full v3' });
    render(WikiHistoryPanel, {
      owner: 'alice',
      repo: 'demo',
      title: 'Home',
      currentVersion: '1:2',
      onRestored: () => {},
    });

    await screen.findByText('v3');
    await fireEvent.click(screen.getByText('fix typo'));
    await waitFor(() =>
      expect(wikiRevision).toHaveBeenCalledWith('alice', 'demo', 'Home', 7, expect.objectContaining({ signal: expect.any(AbortSignal) }))
    );
    expect(await screen.findByText('# full v3')).toBeInTheDocument();
    expect(screen.getByRole('link', { name: 'wiki.open_revision' })).toHaveAttribute(
      'href', '/alice/demo/wiki/Home/history?revision=7',
    );
  });

  it('restores the viewing revision after confirmation', async () => {
    wikiRevision.mockResolvedValue({ ...rev, content: '# full v3' });
    const onRestored = vi.fn();
    render(WikiHistoryPanel, { owner: 'alice', repo: 'demo', title: 'Home', currentVersion: '1:2', onRestored });

    await screen.findByText('v3');
    await fireEvent.click(screen.getByText('fix typo'));
    await screen.findByText('# full v3');

    await fireEvent.click(screen.getByText('wiki.restore_version'));
    await waitFor(() =>
      expect(wikiUpdate).toHaveBeenCalledWith('alice', 'demo', 'Home', '# full v3', '1:2')
    );
    await waitFor(() => expect(onRestored).toHaveBeenCalledTimes(1));
    expect(toastSuccess).toHaveBeenCalledWith('wiki.restored');
  });

  it('keeps the selected preview when an earlier request finishes late', async () => {
    const earlier: WikiRevisionSummary = { ...summary, id: 6, version: 2, message: 'Previous edit' };
    wikiHistory.mockResolvedValue(history([summary, earlier]));
    let finishFirst!: (revision: WikiRevision) => void;
    wikiRevision.mockImplementationOnce(() => new Promise<WikiRevision>((resolve) => { finishFirst = resolve; }));
    wikiRevision.mockResolvedValueOnce({ ...rev, ...earlier, content: 'Second preview' });
    render(WikiHistoryPanel, { owner: 'alice', repo: 'demo', title: 'Home', currentVersion: '1:2', onRestored: () => {} });

    await fireEvent.click(await screen.findByText('fix typo'));
    await fireEvent.click(screen.getByText('Previous edit'));
    expect(await screen.findByText('Second preview')).toBeInTheDocument();
    await act(() => finishFirst({ ...rev, content: 'Late preview' }));
    expect(screen.getByText('Second preview')).toBeInTheDocument();
    expect(screen.queryByText('Late preview')).toBeNull();
  });
});
