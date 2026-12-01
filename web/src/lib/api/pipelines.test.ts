import { expect, it, vi } from 'vitest';
import { request } from './_base.svelte';
import { pipelines } from './pipelines';

vi.mock('./_base.svelte', () => ({ request: vi.fn() }));

it('sends the selected Git reference as ref_name when triggering a run', () => {
  pipelines.trigger('alice', 'demo', 'refs/tags/v1.0.0');
  expect(request).toHaveBeenCalledWith('/repos/alice/demo/pipelines', {
    method: 'POST',
    body: JSON.stringify({ ref_name: 'refs/tags/v1.0.0' }),
  });
});
