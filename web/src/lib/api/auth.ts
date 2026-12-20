import { request, withApiBase } from './_base.svelte';

export interface AuthLoginResponse {
  token: string;
  user_id: number;
  username: string;
  mfa_required?: boolean;
}

export interface PublicSsoProvider {
  slug: string;
  name: string;
  provider_type: string;
  icon_url: string | null;
}

/** A provider the signed-in user has linked to their account. */
export interface LinkedSsoAccount {
  slug: string;
  name: string;
  provider_username: string;
  email: string;
  /** The stored token has already expired. */
  expired: boolean;
  linked_at: string;
}

export const auth = {
  register: (username: string, email: string, password: string) =>
    request<{ id: number; username: string }>('/users/register', {
      method: 'POST',
      body: JSON.stringify({ username, email, password }),
    }),
  login: (username: string, password: string) =>
    request<AuthLoginResponse>('/users/login', {
      method: 'POST',
      body: JSON.stringify({ username, password }),
    }),
  verifyMfa: (username: string, code: string, backup = false) =>
    request<AuthLoginResponse>('/users/mfa/verify', {
      method: 'POST',
      body: JSON.stringify({ username, code, backup }),
    }),
  me: () =>
    request<{
      id: number;
      username: string;
      email: string;
      is_admin: boolean;
      display_name: string | null;
      /** local | oauth2 | ldap | agent */
      auth_provider?: string;
      has_local_password?: boolean;
    }>('/users/me'),
  forgotPassword: (email: string) =>
    request<{ message: string }>('/users/forgot-password', {
      method: 'POST',
      body: JSON.stringify({ email }),
    }),
  resetPassword: (token: string, newPassword: string) =>
    request<{ token: string; user_id: number; username: string }>('/users/reset-password', {
      method: 'POST',
      body: JSON.stringify({ token, new_password: newPassword }),
    }),
  logout: () =>
    request<{ logged_out: boolean }>('/users/logout', {
      method: 'POST',
    }),
  listSsoProviders: () =>
    request<PublicSsoProvider[]>('/auth/sso/providers'),
  ssoAuthorizeUrl: (slug: string) =>
    withApiBase(`/auth/sso/${encodeURIComponent(slug)}`),
  listLinkedAccounts: () =>
    request<LinkedSsoAccount[]>('/auth/sso/accounts'),
  unlinkAccount: (slug: string) =>
    request<{ unlinked: boolean }>(`/auth/sso/${encodeURIComponent(slug)}/unlink`, {
      method: 'DELETE',
    }),
  /**
   * Renew the stored provider tokens. The answer carries a fresh access token,
   * which is a credential: callers must not render it, only report success.
   */
  refreshAccount: (slug: string) =>
    request<{ access_token: string; expires_in?: number; refresh_token?: string }>(
      `/auth/sso/${encodeURIComponent(slug)}/refresh`,
      { method: 'POST', body: JSON.stringify({}) },
    ),
};
