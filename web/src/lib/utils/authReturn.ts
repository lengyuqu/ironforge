type ReturnUrl = { origin: string; searchParams: Pick<URLSearchParams, "get"> };

// Both forms may be visited before the user signs in. Carry a local path,
// including its query and fragment, through each change of form.
export function authReturnPath(url: ReturnUrl): string {
  const target = url.searchParams.get('redirect');
  if (!target?.startsWith('/') || target.startsWith('//') || target.includes('\\') ||
      Array.from(target).some(c => c.charCodeAt(0) < 32)) return '/dashboard';
  const next = new URL(target, url.origin);
  if (next.origin !== url.origin || next.pathname.startsWith('//') ||
      /^\/(login|register)\/?$/.test(next.pathname)) return '/dashboard';
  return next.pathname + next.search + next.hash;
}

export function authFormLink(form: '/register' | '/login', url: ReturnUrl): string {
  const destination = authReturnPath(url);
  return destination === '/dashboard' ? form : form + '?redirect=' + encodeURIComponent(destination);
}

// Route guards must agree on the destination, even if the layout and page
// both notice a missing session during the same render.
export function loginLink(url: Pick<URL, 'pathname' | 'search' | 'hash'>): string {
  return '/login?redirect=' + encodeURIComponent(url.pathname + url.search + url.hash);
}
