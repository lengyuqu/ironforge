import { fireEvent, render, screen, within } from '@testing-library/svelte';
import { describe, expect, it, vi } from 'vitest';
import OrgGrantReview from './OrgGrantReview.svelte';

const example = {
  organization: 'acme',
  subject: 'alice',
  client: 'ifg',
  requestExpiresAt: '2026-12-26T08:00:00Z',
  current: {
    permission: 'read' as const,
    repositories: [{ id: 1, full_name: 'acme/one' }],
    expires_at: '2026-12-30T08:00:00Z',
  },
  requested: {
    permission: 'write' as const,
    repositories: [{ id: 1, full_name: 'acme/one' }, { id: 2, full_name: 'acme/two' }],
    expires_at: '2026-12-31T08:00:00Z',
  },
};

describe('OrgGrantReview', () => {
  it('shows both sets of bounds before a person can decide', async () => {
    const onDecide = vi.fn();
    render(OrgGrantReview, { ...example, onDecide });
    const current = within(screen.getByRole('region', { name: 'Current authorization' }));
    const requested = within(screen.getByRole('region', { name: 'Requested authorization' }));
    expect(current.getByText('Read')).toBeInTheDocument();
    expect(current.queryByText('acme/two')).toBeNull();
    expect(requested.getByText('Read and write')).toBeInTheDocument();
    expect(requested.getByText('acme/two')).toBeInTheDocument();
    const expires = requested.getByTitle(example.requested.expires_at);
    expect(expires).toHaveAttribute('datetime', example.requested.expires_at);
    expect(expires.textContent).not.toBe(example.requested.expires_at);
    expect(screen.getByTitle(example.requestExpiresAt)).toHaveAttribute('datetime', example.requestExpiresAt);
    expect(screen.getByText('@alice')).toBeInTheDocument();
    expect(onDecide).not.toHaveBeenCalled();
    await fireEvent.click(screen.getByRole('button', { name: 'Approve grant' }));
    expect(onDecide).toHaveBeenCalledExactlyOnceWith(true);
  });

  it('describes empty bounds and disables both actions during submission', async () => {
    const onDecide = vi.fn();
    const { rerender } = render(OrgGrantReview, {
      ...example, current: null, requested: { ...example.requested, repositories: [] },
      busy: true, onDecide,
    });
    expect(screen.getByText('No active grant.')).toBeInTheDocument();
    expect(screen.getByText('No repositories')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Approve grant' })).toBeDisabled();
    expect(screen.getByRole('button', { name: 'Deny request' })).toBeDisabled();
    await rerender({ busy: false });
    await fireEvent.click(screen.getByRole('button', { name: 'Deny request' }));
    expect(onDecide).toHaveBeenCalledExactlyOnceWith(false);
  });
});
