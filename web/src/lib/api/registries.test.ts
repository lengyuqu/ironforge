import { describe, it, expect, vi } from 'vitest';

// The API base is read at module load from VITE_API_BASE; the default build has
// none, so the client must still prefix '/api/v1'.
vi.stubEnv('VITE_API_BASE', '');

const downloadApiFile = vi.hoisted(() => vi.fn());
vi.mock('$lib/api/_base.svelte', async (importOriginal) => {
  const actual = await importOriginal<typeof import('$lib/api/_base.svelte')>();
  return { ...actual, downloadApiFile: (...a: unknown[]) => downloadApiFile(...a) };
});

import { skillRegistry, mcpRegistry } from './registries';

describe('registry download URLs', () => {
  it('prefixes the archive link with the API base', () => {
    const url = skillRegistry.archiveUrl('alice', 'demo', 'reviewer', '1.2.0');
    expect(url).toBe('/api/v1/repos/alice/demo/skills/reviewer/versions/1.2.0/archive');
  });

  it('leaves the archive path bare for downloadApiFile, which adds the base', () => {
    expect(skillRegistry.archivePath('alice', 'demo', 'reviewer', '1.2.0')).toBe(
      '/repos/alice/demo/skills/reviewer/versions/1.2.0/archive',
    );
  });

  it('encodes the skill name and version', () => {
    const url = skillRegistry.archiveUrl('alice', 'demo', 'my skill', '1.2.0+build');
    expect(url).toContain('/skills/my%20skill/');
    expect(url).toContain('/versions/1.2.0%2Bbuild/');
  });
});

describe('registry api surface', () => {
  it('exposes resolve on both registries', () => {
    expect(typeof skillRegistry.resolve).toBe('function');
    expect(typeof mcpRegistry.resolve).toBe('function');
  });
});