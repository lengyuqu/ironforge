import { describe, it, expect, vi, afterEach } from 'vitest';
import { request, ApiError, UNAUTHORIZED_EVENT } from './_base.svelte';

// Session-expiry contract (M-4 follow-up): when a non-auth API call answers
// 401, `request()` must fire UNAUTHORIZED_EVENT exactly once (the root layout
// listens for it, clears auth state and redirects to /login) and reject with
// an ApiError carrying the status. Auth endpoints answer 401 during normal
// flows (wrong password, expired MFA challenge) and must NOT fire the event.
describe('request() 401 handling', () => {
  const originalFetch = globalThis.fetch;

  afterEach(() => {
    globalThis.fetch = originalFetch;
    vi.restoreAllMocks();
  });

  function mockFetch(status: number, body: unknown) {
    return vi.fn().mockResolvedValue(
      new Response(JSON.stringify(body), {
        status,
        headers: { 'Content-Type': 'application/json' },
      }),
    );
  }

  it('fires UNAUTHORIZED_EVENT and rejects with ApiError(401) for non-auth paths', async () => {
    globalThis.fetch = mockFetch(401, { error: { message: 'authentication required' } });
    const fired = vi.fn();
    window.addEventListener(UNAUTHORIZED_EVENT, fired);
    try {
      await expect(request('/repos/alice/demo')).rejects.toMatchObject({
        name: 'ApiError',
        status: 401,
        message: 'authentication required',
      });
      expect(fired).toHaveBeenCalledTimes(1);
    } finally {
      window.removeEventListener(UNAUTHORIZED_EVENT, fired);
    }
  });

  it('does not fire UNAUTHORIZED_EVENT for auth paths', async () => {
    globalThis.fetch = mockFetch(401, { error: { message: 'bad credentials' } });
    const fired = vi.fn();
    window.addEventListener(UNAUTHORIZED_EVENT, fired);
    try {
      await expect(request('/auth/login')).rejects.toBeInstanceOf(ApiError);
      expect(fired).not.toHaveBeenCalled();
    } finally {
      window.removeEventListener(UNAUTHORIZED_EVENT, fired);
    }
  });

  it('does not fire UNAUTHORIZED_EVENT for non-401 errors', async () => {
    globalThis.fetch = mockFetch(500, { error: { message: 'boom' } });
    const fired = vi.fn();
    window.addEventListener(UNAUTHORIZED_EVENT, fired);
    try {
      await expect(request('/repos/alice/demo')).rejects.toMatchObject({
        status: 500,
        message: 'boom',
      });
      expect(fired).not.toHaveBeenCalled();
    } finally {
      window.removeEventListener(UNAUTHORIZED_EVENT, fired);
    }
  });

  it('extracts the backend error envelope message into ApiError', async () => {
    globalThis.fetch = mockFetch(403, { error: { code: 'forbidden', message: 'no access' } });
    const err = await request('/repos/alice/demo').catch((e: unknown) => e);
    expect(err).toBeInstanceOf(ApiError);
    expect((err as ApiError).message).toBe('no access');
    expect((err as ApiError).status).toBe(403);
  });
});

describe('ApiError details', () => {
  it('keeps the structured error.details from the envelope', async () => {
    const { ApiError } = await import('./_base.svelte');
    const e = new ApiError('cycle', 409, 'DEPENDENCY_CYCLE', { path: ['a', 'b', 'a'] });
    expect(e.details).toEqual({ path: ['a', 'b', 'a'] });
    expect(new ApiError('x', 500).details).toBeUndefined();
  });

  it('preserves conflict reasons for clients that need a fresh preview', async () => {
    const fetchMock = vi.spyOn(globalThis, 'fetch').mockResolvedValueOnce(new Response(JSON.stringify({
      error: { code: 'CONFLICT', reason: 'REF_ADVANCED', message: 'branch moved', details: { current_sha: 'next' } },
    }), { status: 409 }));
    try {
      await expect(request('/repos/alice/demo')).rejects.toMatchObject({
        status: 409, code: 'CONFLICT', reason: 'REF_ADVANCED', details: { current_sha: 'next' },
      });
    } finally {
      fetchMock.mockRestore();
    }
  });
});

describe('request() empty responses, legacy errors, and signal propagation', () => {
  const originalFetch = globalThis.fetch;

  afterEach(() => {
    globalThis.fetch = originalFetch;
    vi.restoreAllMocks();
  });

  it('returns undefined for 204 No Content and empty response bodies', async () => {
    globalThis.fetch = vi.fn().mockResolvedValueOnce(new Response(null, { status: 204 }));
    expect(await request('/empty-204')).toBeUndefined();

    globalThis.fetch = vi.fn().mockResolvedValueOnce(new Response('   ', { status: 200 }));
    expect(await request('/empty-200')).toBeUndefined();
  });

  it('parses legacy error payloads and falls back to HTTP status when non-JSON', async () => {
    globalThis.fetch = vi.fn().mockResolvedValueOnce(
      new Response(JSON.stringify({ message: 'plain error' }), {
        status: 400,
        headers: { 'Content-Type': 'application/json' },
      }),
    );
    await expect(request('/bad')).rejects.toMatchObject({ status: 400, message: 'plain error' });

    globalThis.fetch = vi.fn().mockResolvedValueOnce(
      new Response(JSON.stringify({ error: 'string error' }), {
        status: 422,
        headers: { 'Content-Type': 'application/json' },
      }),
    );
    await expect(request('/unproc')).rejects.toMatchObject({ status: 422, message: 'string error' });

    globalThis.fetch = vi.fn().mockResolvedValueOnce(new Response('bad gateway', { status: 502 }));
    await expect(request('/gw')).rejects.toMatchObject({ status: 502, message: 'HTTP 502' });
  });

  it('forwards caller AbortSignal to fetch and aborts even with active timeoutMs', async () => {
    const controller = new AbortController();
    const fetchMock = vi.fn().mockResolvedValue(new Response(JSON.stringify({ ok: true }), { status: 200 }));
    globalThis.fetch = fetchMock;

    await request('/probe', { signal: controller.signal, timeoutMs: 5000 });
    const passedInit = fetchMock.mock.calls[0][1] as RequestInit;
    expect(passedInit.signal).toBeDefined();
    expect(passedInit.signal?.aborted).toBe(false);

    controller.abort();
    expect(passedInit.signal?.aborted).toBe(true);
  });
});
