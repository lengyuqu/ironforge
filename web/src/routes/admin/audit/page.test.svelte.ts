import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, fireEvent, waitFor } from '@testing-library/svelte';
import type { AuditLogEntry } from '$lib/api/client.svelte';

const listAuditLogsMock = vi.hoisted(() => vi.fn());
const getAuditLogMock = vi.hoisted(() => vi.fn());
const gotoMock = vi.hoisted(() => vi.fn());
const authFlags = vi.hoisted(() => ({ ready: true, loggedIn: true, admin: true }));

let currentUrl = $state(new URL('http://localhost/admin/audit'));

vi.mock('$app/state', () => ({
  page: {
    get url() {
      return currentUrl;
    },
    params: {},
  },
}));
vi.mock('$app/navigation', () => ({ goto: (...a: unknown[]) => gotoMock(...a) }));
vi.mock('$lib/stores/auth.svelte', () => ({
  isAuthReady: () => authFlags.ready,
  isLoggedIn: () => authFlags.loggedIn,
  isAdmin: () => authFlags.admin,
}));
vi.mock('$lib/api/client.svelte', () => ({
  admin: {
    listAuditLogs: (...a: unknown[]) => listAuditLogsMock(...a),
    getAuditLog: (...a: unknown[]) => getAuditLogMock(...a),
  },
}));
vi.mock('$lib/i18n', () => {
  const t = (key: string, params?: Record<string, unknown>) =>
    params && typeof params === 'object' ? `${key} ${JSON.stringify(params)}` : key;
  return {
    createT: () => t,
    t,
    formatDate: (iso: string) => `d(${iso})`,
    formatDateTime: (iso: string) => `dt(${iso})`,
  };
});

import Page from './+page.svelte';

function makeLog(id: number): AuditLogEntry {
  return {
    id,
    user_id: 7,
    username: 'alice',
    action: 'user.login',
    resource_type: 'user',
    resource_id: 7,
    resource_name: 'alice',
    ip_address: '127.0.0.1',
    details: null,
    created_at: '2026-11-27T00:00:00Z',
  };
}

describe('/admin/audit/+page.svelte', () => {
  beforeEach(() => {
    currentUrl = new URL('http://localhost/admin/audit');
    authFlags.ready = true;
    authFlags.loggedIn = true;
    authFlags.admin = true;
    listAuditLogsMock.mockReset();
    getAuditLogMock.mockReset();
    gotoMock.mockReset();
  });

  it('redirects unauthenticated users to /login and non-admin users to /dashboard', () => {
    currentUrl = new URL('http://localhost/admin/audit?page=2#events');
    authFlags.loggedIn = false;
    authFlags.admin = false;
    render(Page);
    expect(gotoMock).toHaveBeenCalledWith('/login?redirect=%2Fadmin%2Faudit%3Fpage%3D2%23events');
    expect(listAuditLogsMock).not.toHaveBeenCalled();

    gotoMock.mockReset();
    authFlags.loggedIn = true;
    authFlags.admin = false;
    render(Page);
    expect(gotoMock).toHaveBeenCalledWith('/dashboard');
    expect(listAuditLogsMock).not.toHaveBeenCalled();
  });

  it('loads exact account and time filters, and keeps them through pagination', async () => {
    const startTime = '2026-11-27T00:00:30Z';
    currentUrl = new URL('http://localhost/admin/audit?action=user.login&resource_type=user&user_id=7&on_behalf_of_user_id=4&page=2');
    currentUrl.searchParams.set('start_time', startTime);
    listAuditLogsMock.mockResolvedValue({
      logs: [makeLog(11)],
      total: 45,
      per_page: 20,
    });

    render(Page);

    await waitFor(() =>
      expect(listAuditLogsMock).toHaveBeenCalledWith({
        page: 2,
        per_page: 20,
        action: 'user.login',
        resource_type: 'user',
        user_id: '7',
        on_behalf_of_user_id: '4',
        start_time: startTime,
        end_time: undefined,
      }, expect.objectContaining({ signal: expect.any(AbortSignal) })),
    );
    expect(await screen.findByText('User: alice')).toBeInTheDocument();

    // Pagination next / prev preserves filters while updating ?page=
    await fireEvent.click(screen.getByRole('button', { name: /common\.next/ }));
    const next = new URL(gotoMock.mock.lastCall![0], currentUrl);
    expect(next.searchParams.get('page')).toBe('3');
    expect(next.searchParams.get('user_id')).toBe('7');
    expect(next.searchParams.get('on_behalf_of_user_id')).toBe('4');
    expect(next.searchParams.get('start_time')).toBe(startTime);

    await fireEvent.click(screen.getByRole('button', { name: /common\.previous/ }));
    expect(new URL(gotoMock.mock.lastCall![0], currentUrl).searchParams.has('page')).toBe(false);

    await fireEvent.input(screen.getByLabelText('admin.audit.fields.action'), { target: { value: 'repo.create' } });
    await fireEvent.click(screen.getByRole('button', { name: 'admin.login_attempts.apply' }));
    const applied = new URL(gotoMock.mock.lastCall![0], currentUrl);
    expect(applied.searchParams.get('action')).toBe('repo.create');
    expect(applied.searchParams.get('start_time')).toBe(startTime);
    expect(applied.searchParams.has('page')).toBe(false);

    await fireEvent.click(screen.getByRole('button', { name: 'admin.audit.clear_filters' }));
    expect(gotoMock).toHaveBeenCalledWith('/admin/audit', { reset: false });
  });

  it('can filter directly by the represented user in the audit record', async () => {
    currentUrl = new URL('http://localhost/admin/audit?action=user.login');
    const log: AuditLogEntry = {
      ...makeLog(11), on_behalf_of_user_id: 9,
      user_ref: { kind: 'agent', owner_id: 9, owner_username: 'operator' },
    };
    listAuditLogsMock.mockResolvedValue({ logs: [log], total: 1, per_page: 20 });
    getAuditLogMock.mockResolvedValue(log);
    render(Page);

    await fireEvent.click(await screen.findByRole('button', { name: 'admin.audit.fields.details' }));
    expect(await screen.findByText('operator (#9)')).toBeInTheDocument();
    await fireEvent.click(screen.getByRole('button', { name: 'admin.audit.filter_subject' }));
    expect(gotoMock).toHaveBeenCalledWith('/admin/audit?action=user.login&on_behalf_of_user_id=9', { reset: false });
  });
});
