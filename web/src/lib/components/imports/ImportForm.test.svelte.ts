import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, fireEvent, waitFor } from '@testing-library/svelte';

vi.mock('$lib/i18n', () => ({
  createT: () => (key: string, fallbackOrParams?: string | Record<string, unknown>) =>
    typeof fallbackOrParams === 'string' ? fallbackOrParams : key,
}));

const importsStart = vi.fn();
vi.mock('$lib/api/client.svelte', () => ({
  imports: { start: (...a: unknown[]) => importsStart(...a) },
}));

const toastSuccess = vi.fn();
const toastError = vi.fn();
vi.mock('$lib/components/toast.svelte', () => ({
  toast: {
    success: (...a: unknown[]) => toastSuccess(...a),
    error: (...a: unknown[]) => toastError(...a),
  },
}));

import ImportForm from './ImportForm.svelte';

describe('ImportForm.svelte', () => {
  beforeEach(() => {
    importsStart.mockReset();
    toastSuccess.mockClear();
    toastError.mockClear();
  });

  it('renders the platform picker with metadata options enabled for github', () => {
    render(ImportForm, { initialOwner: 'alice', onStarted: () => {} });

    const platformSelect = document.querySelector('select')!;
    expect(platformSelect.querySelectorAll('option')).toHaveLength(5);

    const checkboxes = Array.from(
      document.querySelectorAll<HTMLInputElement>('fieldset input[type="checkbox"]')
    );
    // Repository / Issues / PRs / Releases / Labels / Milestones default on;
    // Wiki defaults off.
    expect(checkboxes.map((c) => c.checked)).toEqual([true, true, true, false, true, true, true]);
    expect(checkboxes[1].disabled).toBe(false); // metadata import supported
    expect(screen.getByText('imports.start')).toBeDisabled();
  });

  it('submits the full payload and resets the source url on success', async () => {
    importsStart.mockResolvedValue(undefined);
    const onStarted = vi.fn();
    render(ImportForm, { initialOwner: 'alice', onStarted });

    await fireEvent.input(screen.getByLabelText('imports.source_url'), {
      target: { value: 'https://github.com/example/project' },
    });
    await fireEvent.input(screen.getByLabelText('imports.target_repo'), {
      target: { value: 'renamed' },
    });
    await fireEvent.input(screen.getByLabelText(/imports.source_token/), {
      target: { value: 'tok123' },
    });
    await fireEvent.submit(document.querySelector('form')!);

    await waitFor(() =>
      expect(importsStart).toHaveBeenCalledWith({
        platform: 'github',
        source_url: 'https://github.com/example/project',
        target_owner: 'alice',
        import_repo: true,
        import_issues: true,
        import_pull_requests: true,
        import_wiki: false,
        import_releases: true,
        import_labels: true,
        import_milestones: true,
        target_name: 'renamed',
        auth_token: 'tok123',
      })
    );
    await waitFor(() => expect(onStarted).toHaveBeenCalledTimes(1));
    await waitFor(() => expect(toastSuccess).toHaveBeenCalledWith('imports.queued'));
    expect(
      (screen.getByLabelText('imports.source_url') as HTMLInputElement).value
    ).toBe('');
  });

  it('starts a CNB import with supported metadata and saved credentials', async () => {
    importsStart.mockResolvedValue(undefined);
    render(ImportForm, { initialOwner: 'alice', onStarted: () => {} });

    await fireEvent.change(screen.getByLabelText('imports.platform'), { target: { value: 'cnb' } });
    const source = screen.getByLabelText('imports.source_url');
    expect(source).toHaveAttribute('placeholder', 'https://cnb.cool/example/project');
    await fireEvent.input(source, { target: { value: 'https://cnb.cool/example/project' } });
    expect(screen.getByRole('checkbox', { name: 'imports.content_issues' })).toBeEnabled();
    expect(screen.getByRole('checkbox', { name: 'imports.content_pulls' })).toBeEnabled();
    expect(screen.getByRole('checkbox', { name: 'imports.content_labels' })).toBeEnabled();
    expect(screen.getByRole('checkbox', { name: 'imports.content_releases' })).toBeDisabled();
    expect(screen.getByRole('checkbox', { name: 'imports.content_wiki' })).toBeDisabled();
    expect(screen.getByRole('checkbox', { name: 'imports.content_milestones' })).toBeDisabled();

    await fireEvent.click(screen.getByRole('button', { name: 'imports.start' }));
    await waitFor(() => expect(importsStart).toHaveBeenCalledWith({
      platform: 'cnb',
      source_url: 'https://cnb.cool/example/project',
      target_owner: 'alice',
      import_repo: true,
      import_issues: true,
      import_pull_requests: true,
      import_wiki: false,
      import_releases: false,
      import_labels: true,
      import_milestones: false,
    }));
  });

  it('submits the chosen organization slug as the target owner', async () => {
    importsStart.mockResolvedValue(undefined);
    render(ImportForm, {
      initialOwner: 'alice',
      organizations: [{ name: 'platform-team', display_name: 'Platform Team' }],
      onStarted: () => {},
    });

    expect(screen.getByRole('option', { name: 'Platform Team (@platform-team)' })).toBeInTheDocument();
    await fireEvent.change(screen.getByLabelText('imports.target_owner'), {
      target: { value: 'platform-team' },
    });
    await fireEvent.input(screen.getByLabelText('imports.source_url'), {
      target: { value: 'https://github.com/example/project' },
    });
    await fireEvent.click(screen.getByRole('button', { name: 'imports.start' }));

    await waitFor(() => expect(importsStart).toHaveBeenCalledWith(expect.objectContaining({
      target_owner: 'platform-team',
    })));
  });

  it('prefills a joined organization and offers supported Gitea metadata', async () => {
    render(ImportForm, {
      initialOwner: 'alice',
      preferredOwner: 'platform-team',
      organizations: [{ name: 'platform-team', display_name: 'Platform Team' }],
      onStarted: () => {},
    });

    expect(screen.getByLabelText('imports.target_owner')).toHaveValue('platform-team');
    await fireEvent.change(screen.getByLabelText('imports.platform'), { target: { value: 'gitea' } });
    for (const kind of ['issues', 'pulls', 'labels', 'releases', 'milestones']) {
      expect(screen.getByRole('checkbox', { name: `imports.content_${kind}` })).toBeEnabled();
    }
    expect(screen.getByRole('checkbox', { name: 'imports.content_wiki' })).toBeDisabled();
  });

  it('keeps manual entry for another writable namespace', async () => {
    importsStart.mockResolvedValue(undefined);
    render(ImportForm, { initialOwner: 'alice', onStarted: () => {} });

    await fireEvent.change(screen.getByLabelText('imports.target_owner'), {
      target: { value: ':manual' },
    });
    await fireEvent.input(screen.getByLabelText('imports.owner_manual'), {
      target: { value: ' shared-owner ' },
    });
    await fireEvent.input(screen.getByLabelText('imports.source_url'), {
      target: { value: 'https://github.com/example/project' },
    });
    await fireEvent.click(screen.getByRole('button', { name: 'imports.start' }));

    await waitFor(() => expect(importsStart).toHaveBeenCalledWith(expect.objectContaining({
      target_owner: 'shared-owner',
    })));
  });

  it('toasts when the import cannot be started', async () => {
    importsStart.mockRejectedValue(new Error('invalid url'));
    render(ImportForm, { initialOwner: 'alice', onStarted: () => {} });

    await fireEvent.input(screen.getByLabelText('imports.source_url'), {
      target: { value: 'https://github.com/example/project' },
    });
    await fireEvent.submit(document.querySelector('form')!);

    await waitFor(() => expect(toastError).toHaveBeenCalledWith('invalid url'));
  });
});
