import { render, screen } from '@testing-library/svelte';
import { tick } from 'svelte';
import { afterEach, expect, it, vi } from 'vitest';

const api = vi.hoisted(() => ({
  list: vi.fn(),
  unreadCount: vi.fn(),
}));

vi.mock('$app/state', () => ({
  page: { url: new URL('http://localhost/notifications') },
}));
vi.mock('$app/navigation', () => ({ goto: vi.fn() }));
vi.mock('$lib/api/client.svelte', async () => ({
  ...(await import('$lib/api/websockets')),
  notifications: api,
}));
vi.mock('$lib/stores/auth.svelte', () => ({
  getUser: () => ({ id: 1 }),
  isLoggedIn: () => true,
}));
vi.mock('$lib/i18n', () => ({
  createT: () => (key: string) => key,
  formatDateTime: (value: string) => value,
}));

import Page from './+page.svelte';

class FakeSocket extends EventTarget {
  static instances: FakeSocket[] = [];
  onopen?: () => void;
  onclose?: () => void;

  constructor() {
    super();
    FakeSocket.instances.push(this);
  }

  open() {
    this.dispatchEvent(new Event('open'));
    this.onopen?.();
  }

  close() {
    this.dispatchEvent(new Event('close'));
    this.onclose?.();
  }
}

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

it('restores the live status and refreshes notifications when the socket reconnects', async () => {
  vi.useFakeTimers();
  vi.stubGlobal('WebSocket', FakeSocket);
  FakeSocket.instances = [];
  api.list.mockReset().mockResolvedValueOnce({ data: [], pagination: { total: 0 } });
  api.unreadCount.mockReset().mockResolvedValueOnce({ unread_count: 0 });

  const { unmount } = render(Page);
  expect(api.list).toHaveBeenCalledTimes(1);
  expect(screen.getByText(/nav.offline/)).toBeInTheDocument();

  const [first] = FakeSocket.instances;
  first.open();
  await tick();
  expect(screen.getByText(/nav.live/)).toBeInTheDocument();
  expect(api.list).toHaveBeenCalledTimes(1);

  first.close();
  await tick();
  expect(screen.getByText(/nav.offline/)).toBeInTheDocument();
  await vi.advanceTimersByTimeAsync(1000);

  api.list.mockResolvedValueOnce({
    data: [{ id: 1, event_type: 'push', title: 'Arrived while offline', is_read: false, created_at: '' }],
    pagination: { total: 1 },
  });
  api.unreadCount.mockResolvedValueOnce({ unread_count: 1 });
  expect(FakeSocket.instances).toHaveLength(2);
  FakeSocket.instances[1].open();
  await vi.advanceTimersByTimeAsync(0);
  await tick();

  expect(screen.getByText(/nav.live/)).toBeInTheDocument();
  expect(screen.getByText('Arrived while offline')).toBeInTheDocument();
  expect(api.list).toHaveBeenCalledTimes(2);
  expect(api.unreadCount).toHaveBeenCalledTimes(2);
  unmount();
});
