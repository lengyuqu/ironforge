import assert from 'node:assert/strict';
import { mkdtempSync, writeFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { readContractSource } from './contract-source.mjs';

test('contract sources follow re-exports and child components but not unrelated fixtures', (t) => {
  const dir = mkdtempSync(join(tmpdir(), 'contract-source-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const write = (file, text) => writeFileSync(join(dir, file), text);
  write('client.svelte.ts', "export { repos } from './repos';");
  write('repos.ts', 'export const repos = { list: () => [] };');
  write('fixtures.test.ts', "const unrelated = 'never match this';");
  const client = readContractSource(join(dir, 'client.svelte.ts'));
  assert.match(client, /list:/);
  assert.doesNotMatch(client, /unrelated/);
  write('Parent.svelte', "import Child from './Child.svelte';");
  write('Child.svelte', "import Parent from './Parent.svelte';\n<p>Rendered content</p>");
  const page = readContractSource(join(dir, 'Parent.svelte'));
  assert.equal(page.match(/Rendered content/g)?.length, 1);
  assert.doesNotMatch(page, /unrelated/);
  write('Child.svelte', "import Missing from './Missing.svelte';");
  assert.throws(() => readContractSource(join(dir, 'Parent.svelte')), { code: 'ENOENT' });
});
