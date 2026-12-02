import { expect, it, vi } from 'vitest';
import { request } from './_base.svelte';
import { pipelines } from './pipelines';

vi.mock('./_base.svelte', async (importOriginal) => ({
  ...(await importOriginal<typeof import('./_base.svelte')>()),
  request: vi.fn(),
}));

it('sends the selected Git reference as ref_name when triggering a run', () => {
  pipelines.trigger('alice', 'demo', 'refs/tags/v1.0.0');
  expect(request).toHaveBeenCalledWith('/repos/alice/demo/pipelines', {
    method: 'POST',
    body: JSON.stringify({ ref_name: 'refs/tags/v1.0.0' }),
  });
});

it('sends pipeline filters with the original Git reference', () => {
  pipelines.list('alice', 'demo', 2, 20, { status: 'failed', trigger: 'manual', ref: 'feature/ship+qa' });
  const path = vi.mocked(request).mock.lastCall?.[0];
  const url = new URL(path!, 'https://example.test');
  expect(url.pathname).toBe('/repos/alice/demo/pipelines');
  expect(Object.fromEntries(url.searchParams)).toEqual({
    page: '2', per_page: '20', status: 'failed', trigger: 'manual', ref: 'feature/ship+qa',
  });
});
