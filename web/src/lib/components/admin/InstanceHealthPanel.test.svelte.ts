import { afterEach, expect, it, vi } from 'vitest';
import { fireEvent, render, screen, waitFor } from '@testing-library/svelte';
import InstanceHealthPanel from './InstanceHealthPanel.svelte';

vi.mock('$lib/i18n', () => ({
  createT: () => (key: string) => key,
  formatDateTime: (date: string) => date,
}));

afterEach(() => vi.unstubAllGlobals());

it('displays a degraded health report from HTTP 503 and refreshes it', async () => {
  const fetchHealth = vi.fn()
    .mockResolvedValueOnce(new Response(JSON.stringify({
      status: 'degraded',
      checks: { database: 'error', filesystem: 'ok' },
    }), { status: 503 }))
    .mockResolvedValueOnce(new Response(JSON.stringify({
      status: 'ok',
      checks: { database: 'ok' },
    })));
  vi.stubGlobal('fetch', fetchHealth);

  render(InstanceHealthPanel);
  expect(await screen.findByText('admin.health.status.degraded')).toBeInTheDocument();
  expect(screen.getByText('admin.health.status.error')).toBeInTheDocument();
  expect(screen.queryByRole('alert')).not.toBeInTheDocument();

  await fireEvent.click(screen.getByRole('button', { name: 'admin.health.refresh' }));
  await waitFor(() => expect(screen.getByRole('status')).toHaveTextContent('admin.health.status.ok'));
  expect(fetchHealth).toHaveBeenCalledTimes(2);
});
