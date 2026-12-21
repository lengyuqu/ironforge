import { describe, it, expect } from 'vitest';
import { authFormLink, authReturnPath } from './authReturn';

const origin = 'https://forge.test';
describe('authentication return path', () => {
  it.each(['/settings/device', '/user/demo/issues?q=foo%20bar&state=open#top'])(
    'retains %s when changing forms in either direction', (path) => {
      const login = new URL('/login?redirect=' + encodeURIComponent(path), origin);
      const register = new URL(authFormLink('/register', login), origin);
      expect(authReturnPath(register)).toBe(path);
      expect(authReturnPath(new URL(authFormLink('/login', register), origin))).toBe(path);
    });
  it.each(['', 'relative', '/login', '/register?x=1', '//other.test', 'https://other.test', '/\\other.test', '/folder/..//other.test', '/\n/other.test'])(
    'falls back to the dashboard for an invalid destination %j', (target) => {
      const url = new URL('/login?redirect=' + encodeURIComponent(target), origin);
      expect(authReturnPath(url)).toBe('/dashboard');
      expect(authFormLink('/register', url)).toBe('/register');
    });
});
