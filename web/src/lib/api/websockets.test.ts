import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import {
  connectNotificationWebSocket,
  disconnectNotificationWebSocket,
  connectJobLogWebSocket,
  disconnectJobLogWebSocket,
} from './websockets';

class MockWebSocket {
  static instances: MockWebSocket[] = [];
  url: string;
  closed = false;
  onopen: ((ev: Event) => void) | null = null;
  onmessage: ((ev: MessageEvent) => void) | null = null;
  onerror: ((ev: Event) => void) | null = null;
  onclose: ((ev: CloseEvent) => void) | null = null;

  constructor(url: string) {
    this.url = url;
    MockWebSocket.instances.push(this);
  }

  close = vi.fn(() => {
    if (this.closed) return;
    this.closed = true;
    this.onclose?.(new Event('close') as CloseEvent);
  });

  triggerOpen() {
    this.onopen?.(new Event('open'));
  }

  triggerMessage(data: unknown) {
    const raw = typeof data === 'string' ? data : JSON.stringify(data);
    this.onmessage?.({ data: raw } as MessageEvent);
  }

  triggerClose() {
    if (this.closed) return;
    this.closed = true;
    this.onclose?.(new Event('close') as CloseEvent);
  }
}

describe('websockets.ts', () => {
  beforeEach(() => {
    vi.useFakeTimers();
    MockWebSocket.instances = [];
    vi.stubGlobal('WebSocket', MockWebSocket);
  });

  afterEach(() => {
    disconnectNotificationWebSocket();
    disconnectJobLogWebSocket();
    vi.useRealTimers();
    vi.unstubAllGlobals();
  });

  describe('notification WebSocket', () => {
    it('dispatches parsed JSON messages and ignores invalid JSON', () => {
      const onMessage = vi.fn();
      connectNotificationWebSocket(onMessage);

      expect(MockWebSocket.instances).toHaveLength(1);
      const sock = MockWebSocket.instances[0];
      expect(sock.url).toMatch(/^wss?:\/\/.*\/api\/v1\/ws\/notifications$/);

      sock.triggerMessage('not-json');
      expect(onMessage).not.toHaveBeenCalled();

      const event = { event_type: 'mention', data: { user_id: 1, payload: { issue: 42 } } };
      sock.triggerMessage(event);
      expect(onMessage).toHaveBeenCalledWith(event);
    });

    it('uses exponential backoff (1s, 2s, 4s, ..., capped at 30s) and resets after open', () => {
      connectNotificationWebSocket(vi.fn());

      // Attempt 1: 1000ms
      MockWebSocket.instances[0].triggerClose();
      vi.advanceTimersByTime(999);
      expect(MockWebSocket.instances).toHaveLength(1);
      vi.advanceTimersByTime(1);
      expect(MockWebSocket.instances).toHaveLength(2);

      // Attempt 2: 2000ms
      MockWebSocket.instances[1].triggerClose();
      vi.advanceTimersByTime(1999);
      expect(MockWebSocket.instances).toHaveLength(2);
      vi.advanceTimersByTime(1);
      expect(MockWebSocket.instances).toHaveLength(3);

      // Attempt 3: 4000ms
      MockWebSocket.instances[2].triggerClose();
      vi.advanceTimersByTime(3999);
      expect(MockWebSocket.instances).toHaveLength(3);
      vi.advanceTimersByTime(1);
      expect(MockWebSocket.instances).toHaveLength(4);

      // Successful open resets backoff to 1000ms on next drop.
      MockWebSocket.instances[3].triggerOpen();
      MockWebSocket.instances[3].triggerClose();
      vi.advanceTimersByTime(1000);
      expect(MockWebSocket.instances).toHaveLength(5);

      // Consecutive failures double from 2s up to the 30s cap and stay capped.
      for (const expectedDelay of [2000, 4000, 8000, 16000, 30000, 30000]) {
        const current = MockWebSocket.instances[MockWebSocket.instances.length - 1];
        const countBefore = MockWebSocket.instances.length;
        current.triggerClose();
        vi.advanceTimersByTime(expectedDelay - 1);
        expect(MockWebSocket.instances).toHaveLength(countBefore);
        vi.advanceTimersByTime(1);
        expect(MockWebSocket.instances).toHaveLength(countBefore + 1);
      }
    });

    it('closes prior connection and clears pending reconnect timer when reconnected or disconnected', () => {
      connectNotificationWebSocket(vi.fn());
      const first = MockWebSocket.instances[0];
      first.triggerClose();

      // Pending 1s timer from first session should be cancelled when re-connecting.
      connectNotificationWebSocket(vi.fn());
      expect(MockWebSocket.instances).toHaveLength(2);
      vi.advanceTimersByTime(5000);
      expect(MockWebSocket.instances).toHaveLength(2);

      const second = MockWebSocket.instances[1];
      disconnectNotificationWebSocket();
      expect(second.close).toHaveBeenCalledTimes(1);

      vi.advanceTimersByTime(60_000);
      expect(MockWebSocket.instances).toHaveLength(2);
    });
  });

  describe('job log WebSocket', () => {
    it('sends since offset, advances on chunks across reconnects, and stops on disconnect', () => {
      const onLog = vi.fn();
      const onStatus = vi.fn();
      connectJobLogWebSocket(42, onLog, onStatus, undefined, 5);

      const first = MockWebSocket.instances[0];
      expect(first.url).toMatch(/\/api\/v1\/ws\/job\/42\?since=5$/);

      first.triggerMessage({ type: 'connected' });
      expect(onStatus).toHaveBeenCalledWith('connected');

      first.triggerMessage({
        event_type: 'job_log',
        data: { job_id: 42, log: 'line6\nline7' },
      });
      expect(onLog).toHaveBeenCalledWith('line6\nline7');

      first.triggerClose();
      expect(onStatus).toHaveBeenCalledWith('reconnecting');
      vi.advanceTimersByTime(1000);

      expect(MockWebSocket.instances).toHaveLength(2);
      const second = MockWebSocket.instances[1];
      expect(second.url).toMatch(/\/api\/v1\/ws\/job\/42\?since=7$/);

      disconnectJobLogWebSocket();
      expect(second.close).toHaveBeenCalledTimes(1);
      // Explicit disconnect disables reconnectEnabled and suppresses post-disconnect callbacks.
      expect(onStatus).toHaveBeenCalledTimes(2);
      vi.advanceTimersByTime(60_000);
      expect(MockWebSocket.instances).toHaveLength(2);
    });
  });
});
