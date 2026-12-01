import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, fireEvent, waitFor } from '@testing-library/svelte';

const { listLoginAttempts, navigation, page } = vi.hoisted(() => ({
  listLoginAttempts: vi.fn(),
  navigation: vi.fn(),
  page: { url: new URL('http://localhost/admin/login-attempts') },
}));

vi.mock('$lib/api/client.svelte', () => ({
  admin: { listLoginAttempts: (...a: unknown[]) => listLoginAttempts(...a) },
}));
vi.mock('$app/navigation', () => ({ goto: navigation }));
vi.mock('$app/state', () => ({ page }));

import LoginAttemptsSection from './LoginAttemptsSection.svelte';
import type { LoginAttemptEntry } from '$lib/api/client.svelte';

const attempt: LoginAttemptEntry = {
  id: 1,
  user_id: 2,
  username: 'bob',
  auth_provider: 'password',
  success: false,
  failure_reason: 'bad password',
  ip_address: '192.168.1.9',
  user_agent: 'curl',
  created_at: '2026-09-01T10:00:00Z',
};

describe('LoginAttemptsSection.svelte', () => {
  beforeEach(() => {
    page.url = new URL('http://localhost/admin/login-attempts');
    navigation.mockReset().mockResolvedValue(undefined);
    listLoginAttempts.mockReset().mockResolvedValue({
      attempts: [attempt],
      total: 25,
      page: 1,
      per_page: 20,
    });
  });

  it('renders attempts with status, identity, IP and pagination', async () => {
    render(LoginAttemptsSection);

    expect(await screen.findByText('25 matching events')).toBeInTheDocument();
    expect(screen.getByText('Failed')).toBeInTheDocument();
    expect(screen.getByText('bob')).toBeInTheDocument();
    expect(screen.getByText(/bad password/)).toBeInTheDocument();
    expect(screen.getByText('192.168.1.9')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Previous page' })).toBeDisabled();
    expect(screen.getByRole('button', { name: 'Next page' })).toBeEnabled();
  });

  it('shows the empty state when there are no attempts', async () => {
    listLoginAttempts.mockResolvedValue({ attempts: [], total: 0, page: 1, per_page: 20 });
    render(LoginAttemptsSection);

    expect(await screen.findByText('No matching login attempts.')).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Previous page' })).toBeNull();
  });

  it('writes filters to the URL and resets the page on apply', async () => {
    page.url.search = '?page=3';
    listLoginAttempts.mockResolvedValue({
      attempts: [attempt],
      total: 50,
      page: 3,
      per_page: 20,
    });
    render(LoginAttemptsSection);
    await screen.findByText('50 matching events');

    await fireEvent.input(screen.getByLabelText('Username'), { target: { value: '  bob ' } });
    const result = screen.getByLabelText<HTMLSelectElement>('Result');
    result.value = 'failure';
    await fireEvent.change(result);
    await fireEvent.click(screen.getByRole('button', { name: 'Apply' }));
    expect(navigation).toHaveBeenCalledWith(
      '/admin/login-attempts?username=bob&status=failure',
      { keepFocus: true },
    );
  });

  it('uses the applied filters for refresh and pagination even with unsaved edits', async () => {
    page.url.search = '?username=bob&status=failure';
    render(LoginAttemptsSection);
    await screen.findByText('25 matching events');

    await fireEvent.input(screen.getByLabelText('Username'), { target: { value: 'unsaved' } });
    await fireEvent.click(screen.getByRole('button', { name: 'Refresh' }));
    await waitFor(() => expect(listLoginAttempts).toHaveBeenCalledTimes(2));
    expect(listLoginAttempts).toHaveBeenLastCalledWith(
      expect.objectContaining({ page: 1, username: 'bob', success: false }),
      expect.objectContaining({ signal: expect.any(AbortSignal) }),
    );

    await fireEvent.click(await screen.findByRole('button', { name: 'Next page' }));
    expect(navigation).toHaveBeenCalledWith(
      '/admin/login-attempts?username=bob&status=failure&page=2',
      { keepFocus: true },
    );
  });

  it('shows a load error and recovers on refresh', async () => {
    listLoginAttempts.mockRejectedValueOnce(new Error('db down'));
    render(LoginAttemptsSection);

    expect(await screen.findByRole('alert')).toHaveTextContent('db down');
    await fireEvent.click(screen.getByRole('button', { name: 'Refresh' }));
    expect(await screen.findByText('25 matching events')).toBeInTheDocument();
    expect(screen.queryByRole('alert')).toBeNull();
  });
});
