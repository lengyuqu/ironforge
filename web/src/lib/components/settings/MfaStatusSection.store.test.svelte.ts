import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen } from '@testing-library/svelte';

// Regression test for the MFA disable form *through the real auth store*.
//
// The component test next to the component mocks `$lib/stores/auth.svelte`, so
// it supplied `auth_provider` directly and passed while the app itself was
// broken: the store copied only id/username/email/is_admin/display_name out of
// `/users/me`, dropping the two fields the form branches on. Every account then
// looked like a local one with a password, and an SSO user was asked for a
// password it does not have. This test mocks the HTTP layer only.

const me = vi.hoisted(() => vi.fn());
const disableWith = vi.hoisted(() => vi.fn());

vi.mock('$lib/api/client.svelte', () => ({
  auth: { me: (...a: unknown[]) => me(...a), logout: vi.fn() },
  mfa: { disableWith: (...a: unknown[]) => disableWith(...a) },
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

import { fetchUser } from '$lib/stores/auth.svelte';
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
    disableWith.mockReset().mockResolvedValue(undefined);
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

  it('still asks a local account for its password', async () => {
    me.mockResolvedValue({
      id: 2,
      username: 'local',
      email: 'local@example.com',
      is_admin: false,
      display_name: null,
      auth_provider: 'local',
      has_local_password: true,
    });
    await fetchUser();
    mount();

    expect(screen.queryByLabelText('settings.mfa.current_password')).not.toBeNull();
    expect(screen.queryByLabelText('settings.mfa.totp_code')).toBeNull();
  });
});