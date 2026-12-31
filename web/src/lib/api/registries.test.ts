import { afterEach, describe, expect, it, vi } from 'vitest';
import { API_BASE, setToken } from './_base.svelte';
import { skillRegistry } from './registries';

describe('skill registry archives', () => {
  afterEach(() => {
    vi.restoreAllMocks();
  });

  it('uses the shared API base and encodes archive path components', () => {
    expect(skillRegistry.archiveUrl('alice', 'tools', 'pdf/forms', '1.0.0+local')).toBe(
      `${API_BASE}/repos/alice/tools/skills/pdf%2Fforms/versions/1.0.0%2Blocal/archive`,
    );
  });

  it('sends session credentials and uses the server filename for a private archive', async () => {
    setToken('test-session');
    const fetchMock = vi.spyOn(globalThis, 'fetch').mockResolvedValue(
      new Response(new Uint8Array([31, 139]), {
        headers: { 'Content-Disposition': 'attachment; filename="private-skill.tar.gz"' },
      }),
    );
    const objectUrl = vi.spyOn(URL, 'createObjectURL').mockReturnValue('blob:skill-test');
    vi.spyOn(URL, 'revokeObjectURL').mockImplementation(() => {});
    const click = vi.spyOn(HTMLAnchorElement.prototype, 'click').mockImplementation(() => {});

    try {
      await skillRegistry.downloadArchive('alice', 'private', 'pdf', '1.0.0');
      expect(fetchMock).toHaveBeenCalledExactlyOnceWith(
        `${API_BASE}/repos/alice/private/skills/pdf/versions/1.0.0/archive`,
        expect.objectContaining({
          credentials: 'include',
          headers: { Authorization: 'Bearer test-session' },
        }),
      );
      expect(objectUrl).toHaveBeenCalledTimes(1);
      expect(click.mock.instances[0]).toHaveAttribute('download', 'private-skill.tar.gz');
    } finally {
      setToken(null);
    }
  });
});
