import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen } from '@testing-library/svelte';

const me = vi.hoisted(() => vi.fn());

vi.mock('$lib/api/client.svelte', () => ({
  auth: { me, login: vi.fn(), verifyMfa: vi.fn() },
  mfa: { disable: vi.fn() },
}));

vi.mock('$lib/components/confirm.svelte', () => ({
  confirmDialog: async () => true,
  promptDialog: async () => null,
}));
vi.mock('$lib/components/toast.svelte', () => ({
  toast: { success: vi.fn(), error: vi.fn() },
}));
vi.mock('$lib/i18n', () => {
  const t = (key: string) => key;
  return { createT: () => t, t, formatDate: (iso: string) => iso };
});

import { auth } from '$lib/api/client.svelte';
import { beginMfa, fetchUser, login, verifyMfa } from '$lib/stores/auth.svelte';
import MfaStatusSection from './MfaStatusSection.svelte';

const status = { total: 8, unused: 5, codes: [] };

function mount() {
  render(MfaStatusSection, {
    backupStatus: status,
    onStartSetup: vi.fn(),
    onDisabled: vi.fn(),
  });
}

describe('MFA disable form for an externally authenticated account', () => {
  beforeEach(() => {
    me.mockReset();
  });

  it('asks for a code, not a password, when the account has no local password', async () => {
    me.mockResolvedValue({
      id: 1,
      username: 'sso',
      email: 'sso@example.com',
      is_admin: false,
      display_name: null,
      auth_provider: 'oauth2',
      has_local_password: false,
    });
    await fetchUser();
    mount();

    expect(screen.queryByLabelText('settings.mfa.totp_code')).not.toBeNull();
    expect(screen.queryByLabelText('settings.mfa.current_password')).toBeNull();
  });

  it('still asks a local account for its password after sign-in', async () => {
    vi.mocked(auth.login).mockResolvedValue({ token: '', user_id: 2, username: 'local' });
    me.mockResolvedValue({
      id: 2,
      username: 'local',
      email: 'local@example.com',
      is_admin: false,
      display_name: null,
      auth_provider: 'local',
      has_local_password: true,
    });
    expect(await login('local', 'fixture')).toBe(true);
    mount();

    expect(screen.queryByLabelText('settings.mfa.current_password')).not.toBeNull();
    expect(screen.queryByLabelText('settings.mfa.totp_code')).toBeNull();
  });

  it('preserves the sign-in method after verifying an MFA challenge', async () => {
    vi.mocked(auth.verifyMfa).mockResolvedValue({ token: '', user_id: 3, username: 'directory' });
    me.mockResolvedValue({
      id: 3,
      username: 'directory',
      email: 'directory@example.com',
      is_admin: false,
      display_name: null,
      auth_provider: 'ldap',
      has_local_password: false,
    });
    beginMfa('directory');
    expect(await verifyMfa('123456')).toBe(true);
    mount();

    expect(screen.queryByLabelText('settings.mfa.totp_code')).not.toBeNull();
  });
});
