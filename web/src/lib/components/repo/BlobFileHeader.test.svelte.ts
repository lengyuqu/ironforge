import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, fireEvent, waitFor } from '@testing-library/svelte';

vi.mock('$lib/i18n', () => ({
  createT: () => (key: string, fallbackOrParams?: string | Record<string, unknown>) =>
    typeof fallbackOrParams === 'string' ? fallbackOrParams : key,
}));

vi.mock('$app/environment', () => ({ browser: true, dev: false }));

const writeText = vi.fn().mockResolvedValue(undefined);
beforeEach(() => {
  Object.defineProperty(navigator, 'clipboard', {
    value: { writeText },
    configurable: true,
    writable: true,
  });
  writeText.mockClear();
});

import BlobFileHeader from './BlobFileHeader.svelte';

const baseProps = {
  owner: 'alice',
  repo: 'demo',
  ref: 'main',
  filePath: 'src/main.rs',
  isText: true,
  isMarkdown: false,
  lineCount: 42,
  size: 1234,
  canEdit: false,
  viewMode: 'source' as const,
  sha: 'abc123',
};

describe('BlobFileHeader.svelte', () => {
  it('renders the file name and the size meta', () => {
    render(BlobFileHeader, { ...baseProps, onToggleView: () => {}, onToggleDelete: () => {} });
    expect(screen.getByText('main.rs')).toBeInTheDocument();
    expect(screen.getByText('repo.lines_count')).toBeInTheDocument();
    const size = document.querySelector('.file-size');
    expect(size?.textContent).toContain('repo.file_size.kb');
  });

  it('copies the file path to the clipboard when copy path is clicked', async () => {
    render(BlobFileHeader, { ...baseProps, onToggleView: () => {}, onToggleDelete: () => {} });

    await fireEvent.click(screen.getByText('repo.blob.copy_path'));
    await waitFor(() => expect(writeText).toHaveBeenCalledWith('src/main.rs'));
    expect(screen.getByText('repo.blob.copied')).toBeInTheDocument();
  });

  it('copies an absolute blob link when copy link is clicked', async () => {
    render(BlobFileHeader, { ...baseProps, onToggleView: () => {}, onToggleDelete: () => {} });

    await fireEvent.click(screen.getByText('repo.blob.copy_link'));
    await waitFor(() =>
      expect(writeText).toHaveBeenCalledWith(
        expect.stringContaining('/alice/demo/blob/src/main.rs')
      )
    );
  });

  it('copies a selected line range at the commit that supplied the file', async () => {
    const commitSha = 'a'.repeat(40);
    render(BlobFileHeader, {
      ...baseProps,
      commitSha,
      lineHash: '#L2-L4',
      onToggleView: () => {},
      onToggleDelete: () => {},
    });

    await fireEvent.click(screen.getByRole('button', { name: 'repo.blob.copy_permalink' }));
    expect(writeText).toHaveBeenCalledWith(
      `${window.location.origin}/alice/demo/blob/src/main.rs?ref=${commitSha}#L2-L4`
    );
  });

  it('shows a disabled edit control when canEdit is false', () => {
    render(BlobFileHeader, { ...baseProps, onToggleView: () => {}, onToggleDelete: () => {} });
    const edit = screen.getByText('repo.edit_file');
    expect(edit.tagName).toBe('SPAN');
  });

  it('renders an edit link when canEdit is true', () => {
    render(BlobFileHeader, {
      ...baseProps,
      canEdit: true,
      onToggleView: () => {},
      onToggleDelete: () => {},
    });
    const link = screen.getByText('repo.edit_file').closest('a') as HTMLAnchorElement;
    expect(link).not.toBeNull();
    expect(link.getAttribute('href')).toContain('/edit/src/main.rs');
  });

  it('toggles view and toggles delete through their callbacks', async () => {
    const onToggleView = vi.fn();
    const onToggleDelete = vi.fn();
    render(BlobFileHeader, {
      ...baseProps,
      isMarkdown: true,
      onToggleView,
      onToggleDelete,
    });

    await fireEvent.click(screen.getByText('repo.blob.rendered'));
    expect(onToggleView).toHaveBeenCalledTimes(1);

    await fireEvent.click(screen.getByText('repo.blob.delete_file'));
    expect(onToggleDelete).toHaveBeenCalledTimes(1);
  });
  it('offers blame for text files and reports its state', async () => {
    const onToggleBlame = vi.fn();
    const { rerender } = render(BlobFileHeader, {
      ...baseProps,
      onToggleView: () => {},
      onToggleDelete: () => {},
      onToggleBlame,
    });

    await fireEvent.click(screen.getByText('repo.blob.blame'));
    expect(onToggleBlame).toHaveBeenCalledTimes(1);
    expect(screen.getByText('repo.blob.blame').getAttribute('aria-pressed')).toBe('false');

    await rerender({ blameActive: true });
    const active = screen.getByText('repo.blob.blame_hide');
    expect(active.getAttribute('aria-pressed')).toBe('true');
  });

  it('hides blame for binary files or when no handler is given', () => {
    const { unmount } = render(BlobFileHeader, {
      ...baseProps,
      isText: false,
      onToggleView: () => {},
      onToggleDelete: () => {},
      onToggleBlame: () => {},
    });
    expect(screen.queryByText('repo.blob.blame')).toBeNull();
    unmount();

    render(BlobFileHeader, { ...baseProps, onToggleView: () => {}, onToggleDelete: () => {} });
    expect(screen.queryByText('repo.blob.blame')).toBeNull();
  });
  it('links to the history of the file at the current ref', () => {
    render(BlobFileHeader, { ...baseProps, onToggleView: () => {}, onToggleDelete: () => {} });
    const link = screen.getByText('repo.blob.history').closest('a') as HTMLAnchorElement;
    expect(link.getAttribute('href')).toBe('/alice/demo/commits?ref=main&path=src%2Fmain.rs');
  });

  it('offers history for binary files too', () => {
    render(BlobFileHeader, {
      ...baseProps,
      isText: false,
      onToggleView: () => {},
      onToggleDelete: () => {},
    });
    expect(screen.getByText('repo.blob.history')).toBeInTheDocument();
  });
});
