import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';

test('split client contracts follow helper templates and reject incorrect routes', (t) => {
  const dir = mkdtempSync(join(tmpdir(), 'ironforge-contract-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const check = () => spawnSync(process.execPath, ['scripts/api-client-contract-check.mjs'], {
    encoding: 'utf8',
    env: { ...process.env, CLIENT_FILES: dir, CLIENT_CONTRACT_STRICT: '1', OPENAPI_SPEC_FILE: join(dir, 'spec.json') },
  });
  writeFileSync(join(dir, 'spec.json'), JSON.stringify({
    paths: { '/repos/{owner}/{name}/collaboration/tasks/{id}': { get: {} } },
  }));
  writeFileSync(join(dir, 'fixture.test.ts'), "request('/mock-only')");
  const source = [
    'const base = (owner: string, repo: string) => `/repos/${owner}/${repo}/collaboration`;',
    'const taskBase = (owner: string, repo: string, taskId: string) => `${base(owner, repo)}/tasks/${taskId}`;',
    'request(`${taskBase(owner, repo, taskId)}`)',
  ].join('\n');
  const file = join(dir, 'client.ts');
  writeFileSync(file, source);
  const pass = check();
  assert.equal(pass.status, 0, pass.stdout + pass.stderr);
  assert.match(pass.stdout, /1 条前端请求/);
  for (const wrong of [source.replace('/tasks/', '/invalid/'), source.replace('${taskId}', '${unrelated}')]) {
    writeFileSync(file, wrong);
    const fail = check();
    assert.equal(fail.status, 1, fail.stdout + fail.stderr);
    assert.match(fail.stdout, /1\/1/);
  }
});
