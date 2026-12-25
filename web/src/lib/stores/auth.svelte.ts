// Auth state store using Svelte 5 runes.
//
// Auth model: HttpOnly Cookie 单轨制.  Backend sets the `ironforge_token` cookie
// on every successful auth flow (login / MFA / SSO / reset-password).  We no
// longer hold a copy of the JWT in JS — `fetchUser()` is the single source
// of truth.  Logout clears both server-side cookie and our local state.

import { auth } from '$lib/api/client.svelte';
import type { User } from '$lib/types/entities';
import { toErrorMessage } from '$lib/utils/error';
import { t } from '$lib/i18n';


/**
 * Build the session user from a `/users/me` answer.
 *
 * Every field the app reads has to be carried over: the security page decides
 * whether turning MFA off asks for a password or for a second-factor code from
 * `auth_provider` / `has_local_password`, and dropping them here made every
 * account look like a local one with a password.
 */
function toUser(me: {
  id: number;
  username: string;
  email: string;
  is_admin?: boolean;
  display_name: string | null;
  auth_provider?: string;
  has_local_password?: boolean;
}): User {
  return {
    id: me.id,
    username: me.username,
    email: me.email,
    is_admin: me.is_admin ?? false,
    display_name: me.display_name,
    // Absent on older servers: fall back to what a local account looks like,
    // which is the behaviour those servers had.
    auth_provider: me.auth_provider ?? 'local',
    has_local_password: me.has_local_password ?? true,
  };
}

let currentUser = $state<User | null>(null);
let isLoading = $state(false);
let error = $state<string | null>(null);
let authReady = $state(false); // True after initial fetchUser() completes
let pendingMfaUsername = $state<string | null>(null);

export function getUser() {
  return currentUser;
}

export function isLoggedIn() {
  return currentUser !== null;
}

export function isAdmin() {
  return currentUser?.is_admin === true;
}

export function getAuthError() {
  return error;
}

export function getAuthLoading() {
  return isLoading;
}

export function isMfaRequired() {
  return pendingMfaUsername !== null;
}

export function beginMfa(username: string) {
  pendingMfaUsername = username;
  error = null;
}

export function isAuthReady() {
  return authReady;
}

export async function login(username: string, password: string) {
  isLoading = true;
  error = null;
  try {
    const res = await auth.login(username, password);
    if (res.mfa_required) {
      currentUser = null;
      pendingMfaUsername = res.username || username;
      return false;
    }

    pendingMfaUsername = null;
    // Backend set-cookie on success; now fetch the full profile.
    const me = await auth.me();
    currentUser = toUser(me);
    return true;
  } catch (e) {
    error = toErrorMessage(e, t('errors.login_failed'));
    return false;
  } finally {
    isLoading = false;
  }
}

export async function verifyMfa(code: string, backup = false) {
  if (!pendingMfaUsername) {
    error = t('auth.login.mfa_not_pending');
    return false;
  }

  isLoading = true;
  error = null;
  try {
    await auth.verifyMfa(pendingMfaUsername, code, backup);
    pendingMfaUsername = null;
    // Backend set-cookie on success; fetch full profile.
    const me = await auth.me();
    currentUser = toUser(me);
    return true;
  } catch (e) {
    error = toErrorMessage(e, t('auth.login.mfa_failed'));
    return false;
  } finally {
    isLoading = false;
  }
}

export async function register(username: string, email: string, password: string) {
  isLoading = true;
  error = null;
  try {
    await auth.register(username, email, password);
    // Auto login after register — backend sets cookie on login.
    return await login(username, password);
  } catch (e) {
    error = toErrorMessage(e, t('errors.register_failed'));
    return false;
  } finally {
    isLoading = false;
  }
}

export async function fetchUser() {
  // Relies purely on HttpOnly cookie — the backend validates it and returns
  // 401 if absent/invalid.  No Bearer header is attached.
  try {
    const me = await auth.me();
    currentUser = toUser(me);
  } catch {
    currentUser = null;
  } finally {
    authReady = true;
  }
}

export async function logout() {
  // Ask the backend to clear the HttpOnly cookie (JS can't read/delete it).
  try {
    await auth.logout();
  } catch {
    // Ignore — cookie may already be cleared or user already logged out.
  }
  currentUser = null;
  pendingMfaUsername = null;
}

/**
 * Clear local auth state WITHOUT calling the backend. Used when a non-auth
 * API call answers 401 (expired session) — the cookie is already gone or
 * invalid, so there is nothing to invalidate server-side.
 */
export function clearAuth() {
  currentUser = null;
  pendingMfaUsername = null;
}
