import { describe, expect, it } from 'vitest';
import { createLatest } from './latest';

describe('createLatest', () => {
  it('marks an earlier load as stale and aborts its signal once a newer load begins', () => {
    const latest = createLatest();
    const first = latest.begin();
    expect(first()).toBe(true);
    expect(first.signal.aborted).toBe(false);

    const second = latest.begin();
    expect(first()).toBe(false);
    expect(first.signal.aborted).toBe(true);
    expect(second()).toBe(true);
    expect(second.signal.aborted).toBe(false);
  });

  it('marks the active load as stale and aborts its signal when invalidate is called', () => {
    const latest = createLatest();
    const current = latest.begin();
    expect(current()).toBe(true);
    expect(current.signal.aborted).toBe(false);

    latest.invalidate();
    expect(current()).toBe(false);
    expect(current.signal.aborted).toBe(true);
  });
});
