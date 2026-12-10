// Vitest setup file — runs once before every test file.
//
// - Imports @testing-library/jest-dom for custom Jest matchers on HTMLElement
//   (toBeInTheDocument, toHaveTextContent, toBeVisible, etc.).
// - Exposes a minimal `globalThis` cleanup hook so Svelte 5 component tests
//   always start from a clean document.

import '@testing-library/jest-dom/vitest';
import { cleanup } from '@testing-library/svelte';
import { afterEach } from 'vitest';

// Node 26 exposes `localStorage` / `sessionStorage` as globals whose value is
// `undefined` unless `--localstorage-file` is set. Vitest only copies a DOM
// key onto `globalThis` when that key is absent, so happy-dom's storage never
// replaces the empty Node binding. Install a memory store before any module
// reads `localStorage` at import time.
installMemoryStorage('localStorage');
installMemoryStorage('sessionStorage');

function installMemoryStorage(name: 'localStorage' | 'sessionStorage') {
  const current = Object.getOwnPropertyDescriptor(globalThis, name);
  // Reading Node's getter prints a warning and returns undefined. A data
  // property with getItem is already a usable store.
  if (current && 'value' in current && typeof current.value?.getItem === 'function') return;

  const data = new Map<string, string>();
  const storage: Storage = {
    get length() {
      return data.size;
    },
    clear: () => data.clear(),
    getItem: (key) => data.get(String(key)) ?? null,
    key: (index) => [...data.keys()][index] ?? null,
    removeItem: (key) => {
      data.delete(String(key));
    },
    setItem: (key, value) => {
      data.set(String(key), String(value));
    },
  };
  Object.defineProperty(globalThis, name, {
    value: storage,
    configurable: true,
    writable: true,
  });
}

afterEach(() => {
  cleanup();
  // Reset any leftover body content from test components that render directly.
  while (document.body.firstChild) {
    document.body.removeChild(document.body.firstChild);
  }
});
