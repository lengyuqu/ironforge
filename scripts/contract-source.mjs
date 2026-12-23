// Source contracts for the split client and Svelte components. Follow the
// public client's re-exports and a page's actual child components, never a
// directory glob (which could satisfy an assertion with test fixtures).
import { readFileSync } from 'node:fs';
import { basename, dirname, resolve } from 'node:path';

export function readContractSource(file, seen = new Set()) {
  const filename = resolve(file);
  if (seen.has(filename)) return '';
  seen.add(filename);
  const source = readFileSync(filename, 'utf8');
  const parts = [source];
  if (basename(filename) === 'client.svelte.ts') {
    for (const [, module] of source.matchAll(/export\s*\{[^}]+\}\s*from\s*['"](\.\/[^'"]+)['"]/g)) {
      parts.push(readContractSource(resolve(dirname(filename), module + '.ts'), seen));
    }
  } else if (filename.endsWith('.svelte')) {
    for (const [, module] of source.matchAll(/import\s+\w+\s+from\s*['"]([^'"]+\.svelte)['"]/g)) {
      if (module.startsWith('$lib/')) {
        parts.push(readContractSource(resolve('web/src/lib', module.slice(5)), seen));
      } else if (module.startsWith('.')) {
        parts.push(readContractSource(resolve(dirname(filename), module), seen));
      }
    }
  }
  return parts.join('\n');
}
