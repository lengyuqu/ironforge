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
  enabled?: boolean;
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
  disable: (proof: { password: string } | { code: string; backup: boolean }) =>
    request<void>('/users/mfa/disable', {
      method: 'POST',
      body: JSON.stringify(proof),
    }),
};
