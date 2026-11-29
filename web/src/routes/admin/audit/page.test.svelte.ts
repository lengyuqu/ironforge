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
    authFlags.loggedIn = false;
    authFlags.admin = false;
    render(Page);
    expect(gotoMock).toHaveBeenCalledWith('/login');
    expect(listAuditLogsMock).not.toHaveBeenCalled();

    gotoMock.mockReset();
    authFlags.loggedIn = true;
    authFlags.admin = false;
    render(Page);
    expect(gotoMock).toHaveBeenCalledWith('/dashboard');
    expect(listAuditLogsMock).not.toHaveBeenCalled();
  });

  it('loads audit logs from URL filters/page and syncs filter/clear/pagination via goto', async () => {
    currentUrl = new URL('http://localhost/admin/audit?action=user.login&resource_type=user&page=2');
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
      }),
    );
    expect(await screen.findByText('User: alice')).toBeInTheDocument();

    // Pagination next / prev preserves filters while updating ?page=
    await fireEvent.click(screen.getByRole('button', { name: /common\.next/ }));
    expect(gotoMock).toHaveBeenCalledWith(
      '/admin/audit?action=user.login&resource_type=user&page=3',
      { keepFocus: true },
    );

    await fireEvent.click(screen.getByRole('button', { name: /common\.previous/ }));
    expect(gotoMock).toHaveBeenCalledWith(
      '/admin/audit?action=user.login&resource_type=user',
      { keepFocus: true },
    );

    // Filter change resets page to 1 (omits ?page=)
    const selects = document.querySelectorAll('select');
    const actionSelect = selects[0] as HTMLSelectElement;
    const orig = HTMLSelectElement.prototype.querySelector;
    const spy = vi
      .spyOn(HTMLSelectElement.prototype, 'querySelector')
      .mockImplementation(function (this: HTMLSelectElement, selector: string) {
        return selector === ':checked' ? (this.options[this.selectedIndex] ?? null) : orig.call(this, selector);
      });
    try {
      await fireEvent.change(actionSelect, { target: { value: 'repo.create' } });
    } finally {
      spy.mockRestore();
    }
    expect(gotoMock).toHaveBeenCalledWith(
      '/admin/audit?action=repo.create&resource_type=user',
      { keepFocus: true },
    );

    // Clear filters removes action, resource_type, and page
    await fireEvent.click(screen.getByRole('button', { name: 'admin.audit.clear_filters' }));
    expect(gotoMock).toHaveBeenCalledWith('/admin/audit', { keepFocus: true });
  });
});
