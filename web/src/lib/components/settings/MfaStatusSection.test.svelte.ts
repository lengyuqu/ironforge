import { describe, it, expect, vi, beforeEach } from 'vitest';

// The app's confirm/prompt dialogs are promise-based UI; route them through the
// stubbed window.confirm / window.prompt so tests keep driving the answer.
vi.mock('$lib/components/confirm.svelte', () => ({
  confirmDialog: async (o: { message: string }) => globalThis.confirm(o.message),
  promptDialog: async (o: { message: string }) => globalThis.prompt(o.message),
}));
import { render, screen, fireEvent, waitFor } from '@testing-library/svelte';

const mfaDisableWith = vi.fn();
const currentUser = vi.hoisted(() => ({ value: null as null | Record<string, unknown> }));

vi.mock('$lib/api/client.svelte', () => ({
  mfa: { disable: (...a: unknown[]) => mfaDisableWith(...a) },
}));

vi.mock('$lib/stores/auth.svelte', () => ({
  getUser: () => currentUser.value,
}));

const toastSuccess = vi.fn();
const toastError = vi.fn();
vi.mock('$lib/components/toast.svelte', () => ({
  toast: { success: (...a: unknown[]) => toastSuccess(...a), error: (...a: unknown[]) => toastError(...a) },
}));

import MfaStatusSection from './MfaStatusSection.svelte';
import type { MfaBackupStatus } from '$lib/api/mfa';

const confirmMock = vi.fn(() => true);

function makeStatus(total = 8, unused = 5): MfaBackupStatus {
  return {
    total,
    unused,
    codes: Array.from({ length: total }, () => ({
      used: true,
      used_at: null,
      created_at: '2026-09-01T00:00:00Z',
    })),
  };
}

function renderSection(backupStatus: MfaBackupStatus | null = makeStatus()) {
  const onStartSetup = vi.fn().mockResolvedValue(undefined);
  const onDisabled = vi.fn().mockResolvedValue(undefined);
  render(MfaStatusSection, { backupStatus, onStartSetup, onDisabled });
  return { onStartSetup, onDisabled };
}

describe('MfaStatusSection.svelte', () => {
  beforeEach(() => {
    mfaDisableWith.mockReset().mockResolvedValue(undefined);
    currentUser.value = null;
    toastSuccess.mockClear();
    toastError.mockClear();
    confirmMock.mockClear().mockReturnValue(true);
    vi.stubGlobal('confirm', confirmMock);
    return () => vi.unstubAllGlobals();
  });

  it('shows the disabled state with a setup button when MFA is off', () => {
    const { onStartSetup } = renderSection(null);

    expect(screen.getByText('Disabled')).toBeInTheDocument();
    expect(screen.getByText('Set up MFA')).toBeInTheDocument();

    fireEvent.click(screen.getByText('Set up MFA'));
    expect(onStartSetup).toHaveBeenCalledTimes(1);
  });

  it('shows the enabled state with backup code counters', () => {
    renderSection(makeStatus(8, 5));

    const status = document.querySelector('.status');
    expect(status?.textContent).toBe('Enabled');
    expect(status?.classList.contains('enabled')).toBe(true);
    expect(screen.getByText('5')).toBeInTheDocument();
    expect(screen.getByText('8')).toBeInTheDocument();
    expect(screen.queryByText('Set up MFA')).not.toBeInTheDocument();
  });

  it('disables MFA with the current password after confirmation', async () => {
    const { onDisabled } = renderSection();

    fireEvent.input(screen.getByLabelText('Current password'), {
      target: { value: 'hunter2' },
    });
    await fireEvent.submit(screen.getByText('Disable MFA').closest('form')!);

    expect(confirmMock).toHaveBeenCalled();
    await waitFor(() => expect(mfaDisableWith).toHaveBeenCalledWith({ password: 'hunter2' }));
    expect(toastSuccess).toHaveBeenCalledWith('MFA disabled');
    await waitFor(() => expect(onDisabled).toHaveBeenCalledTimes(1));
  });

  it('blocks disabling without a password or on confirm dismissal', async () => {
    const { onDisabled } = renderSection();

    await fireEvent.submit(screen.getByText('Disable MFA').closest('form')!);
    expect(toastError).toHaveBeenCalledWith('Current password is required');
    expect(mfaDisableWith).not.toHaveBeenCalled();

    confirmMock.mockReturnValue(false);
    fireEvent.input(screen.getByLabelText('Current password'), {
      target: { value: 'hunter2' },
    });
    await fireEvent.submit(screen.getByText('Disable MFA').closest('form')!);
    expect(mfaDisableWith).not.toHaveBeenCalled();
    expect(onDisabled).not.toHaveBeenCalled();
  });

  it('surfaces disable failures via an error toast', async () => {
    mfaDisableWith.mockRejectedValueOnce(new Error('wrong password'));
    renderSection();

    fireEvent.input(screen.getByLabelText('Current password'), {
      target: { value: 'wrong' },
    });
    await fireEvent.submit(screen.getByText('Disable MFA').closest('form')!);

    await waitFor(() => expect(toastError).toHaveBeenCalledWith('wrong password'));
  });

  // ── An account with no local password ────────────────────────────────

  it('shows setup when the server reports MFA disabled with stale backup codes', () => {
    renderSection({ ...makeStatus(), enabled: false });

    expect(screen.getByText('Set up MFA')).toBeInTheDocument();
    expect(screen.queryByLabelText('Current password')).not.toBeInTheDocument();
  });

  it('shows MFA enabled when the server reports it and no codes remain', () => {
    renderSection({ ...makeStatus(0, 0), enabled: true });

    expect(screen.getByLabelText('Current password')).toBeInTheDocument();
  });

  it('asks an SSO account for a code, not for a password it does not have', () => {
    currentUser.value = { auth_provider: 'oauth2', has_local_password: false };
    renderSection();

    expect(screen.getByLabelText('Authenticator code')).toBeInTheDocument();
    expect(screen.queryByLabelText('Current password')).not.toBeInTheDocument();
    currentUser.value = null;
  });

  it('sends the code, not a password, for an SSO account', async () => {
    currentUser.value = { auth_provider: 'oauth2', has_local_password: false };
    const { onDisabled } = renderSection();

    fireEvent.input(screen.getByLabelText('Authenticator code'), {
      target: { value: '123456' },
    });
    await fireEvent.submit(screen.getByText('Disable MFA').closest('form')!);

    await waitFor(() =>
      expect(mfaDisableWith).toHaveBeenCalledWith({ code: '123456', backup: false }),
    );
    await waitFor(() => expect(onDisabled).toHaveBeenCalledTimes(1));
    currentUser.value = null;
  });

  it('switches an SSO account to a backup code when asked', async () => {
    currentUser.value = { auth_provider: 'oauth2', has_local_password: false };
    renderSection();

    await fireEvent.click(screen.getByLabelText('Use a backup code instead'));
    expect(screen.getByLabelText('Backup code')).toBeInTheDocument();

    fireEvent.input(screen.getByLabelText('Backup code'), { target: { value: 'abcd-efgh' } });
    await fireEvent.submit(screen.getByText('Disable MFA').closest('form')!);

    await waitFor(() =>
      expect(mfaDisableWith).toHaveBeenCalledWith({ code: 'abcd-efgh', backup: true }),
    );
    currentUser.value = null;
  });
});
