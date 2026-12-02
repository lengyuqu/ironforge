import { afterEach, describe, expect, it, vi } from 'vitest';
import { repos } from './repos';

afterEach(() => vi.unstubAllGlobals());

describe('branch deletion request', () => {
  it('previews then pins deletion to the full reviewed commit ID', async () => {
    const sha = 'a'.repeat(40);
    const branch = 'feature/signed+off';
    const fetch = vi.fn()
      .mockResolvedValueOnce(Response.json({ dry_run: true, would_delete: { branch, sha } }))
      .mockResolvedValueOnce(Response.json({ deleted: true, branch, sha }));
    vi.stubGlobal('fetch', fetch);

    await repos.previewBranchDeletion('acme', 'forge', branch);
    await repos.deleteBranch('acme', 'forge', branch, sha);

    const requests = fetch.mock.calls.map(([path, options]) => [new URL(path, 'http://localhost'), options.method] as const);
    expect(requests.map(([url]) => url.pathname)).toEqual([
      '/api/v1/repos/acme/forge/branches/feature/signed%2Boff',
      '/api/v1/repos/acme/forge/branches/feature/signed%2Boff',
    ]);
    expect(requests.map(([url, method]) => [url.search, method])).toEqual([
      ['?dry_run=true', 'DELETE'], [`?expected_sha=${sha}`, 'DELETE'],
    ]);
  });

  it('never sends a deletion request to branch-protection routes or without a full commit ID', () => {
    const fetch = vi.fn();
    vi.stubGlobal('fetch', fetch);
    expect(() => repos.previewBranchDeletion('acme', 'forge', 'protection/1')).toThrow();
    expect(() => repos.deleteBranch('acme', 'forge', 'protection/1', 'a'.repeat(40))).toThrow();
    expect(() => repos.deleteBranch('acme', 'forge', 'topic', 'abcd')).toThrow();
    expect(fetch).not.toHaveBeenCalled();
  });
});
