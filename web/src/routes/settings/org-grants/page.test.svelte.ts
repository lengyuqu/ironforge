import { render, screen } from '@testing-library/svelte';
import { tick } from 'svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';
import Page from './+page.svelte';

const request = vi.hoisted(() => vi.fn());
vi.mock('$app/state', () => ({ page: {
  url: new URL('http://localhost/settings/org-grants?org=acme&request=ae2beff1-873c-4574-901a-cdde00aae52d'),
} }));
vi.mock('$lib/api/_base.svelte', () => ({ request, withApiBase: (path: string) => path }));
vi.mock('$lib/stores/auth.svelte', () => ({ getUser: () => ({ username: 'alice' }) }));

const pending = {
  organization: 'acme', subject: 'alice', client_id: 'ifg', current: null,
  state: 'pending', may_decide: true, review_expires_at: '2026-12-26T12:00:01Z',
  requested: { permission: 'read', repositories: [], expires_at: '2026-12-30T12:00:00Z' },
};

afterEach(() => {
  vi.useRealTimers();
  request.mockReset();
});

describe('organization grant deadlines', () => {
  it('refreshes the server decision at expiry without submitting an answer', async () => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date('2026-12-26T12:00:00Z'));
    request.mockResolvedValueOnce(pending).mockResolvedValueOnce({ ...pending, state: 'expired', may_decide: false });
    render(Page);
    await vi.advanceTimersByTimeAsync(0);
    await tick();
    expect(screen.getByRole('button', { name: 'Approve grant' })).toBeEnabled();
    await vi.advanceTimersByTimeAsync(1200);
    await tick();
    expect(request).toHaveBeenCalledTimes(2);
    expect(request.mock.calls[1][0]).toBe(request.mock.calls[0][0]);
    expect(screen.getByRole('status')).toHaveTextContent(/expired|deadline/i);
    expect(screen.queryByRole('button', { name: 'Approve grant' })).toBeNull();
    await vi.advanceTimersByTimeAsync(60000);
    expect(request).toHaveBeenCalledTimes(2);
  });

  it('shows the decision from another tab when the reviewer returns', async () => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date('2026-12-26T12:00:00Z'));
    request.mockResolvedValueOnce(pending).mockResolvedValueOnce({ ...pending, state: 'denied', may_decide: false });
    render(Page);
    await vi.advanceTimersByTimeAsync(0);
    await tick();
    document.dispatchEvent(new Event('visibilitychange'));
    await vi.advanceTimersByTimeAsync(0);
    await tick();
    expect(screen.getByRole('status')).toHaveTextContent(/denied/i);
    expect(screen.queryByRole('button', { name: 'Approve grant' })).toBeNull();
    await vi.advanceTimersByTimeAsync(2000);
    expect(request).toHaveBeenCalledTimes(2);
  });

  it('cancels a pending deadline when leaving the review', async () => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date('2026-12-26T12:00:00Z'));
    request.mockResolvedValueOnce(pending);
    const { unmount } = render(Page);
    await vi.advanceTimersByTimeAsync(0);
    await tick();
    unmount();
    await vi.advanceTimersByTimeAsync(2000);
    expect(request).toHaveBeenCalledTimes(1);
  });
});
