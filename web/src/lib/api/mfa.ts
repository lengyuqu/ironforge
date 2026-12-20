import { request } from './_base.svelte';

export interface MfaSetupResponse {
  secret: string;
  otpauth_url: string;
  qr_svg: string;
}

export interface MfaEnableResponse {
  enabled: boolean;
  backup_codes: string[];
}

export interface MfaBackupStatus {
  total: number;
  unused: number;
  codes: { used: boolean; used_at?: string | null; created_at: string }[];
}

export const mfa = {
  setup: () =>
    request<MfaSetupResponse>('/users/mfa/setup', { method: 'POST' }),
  enable: (code: string) =>
    request<MfaEnableResponse>('/users/mfa/enable', {
      method: 'POST',
      body: JSON.stringify({ code }),
    }),
  backup: () =>
    request<MfaBackupStatus>('/users/mfa/backup'),
  /**
   * Turn MFA off.
   *
   * An account with a local password proves it with that password. An account
   * created by an SSO provider has none, so it proves possession of the second
   * factor instead: the server refuses a bare session.
   */
  disableWith: (proof: { password?: string; code?: string; backup?: boolean }) =>
    request<void>('/users/mfa/disable', {
      method: 'POST',
      body: JSON.stringify({
        ...(proof.password ? { password: proof.password } : {}),
        ...(proof.code ? { code: proof.code } : {}),
        ...(proof.backup === undefined ? {} : { backup: proof.backup }),
      }),
    }),
};
