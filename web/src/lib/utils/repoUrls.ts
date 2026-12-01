// Shared repo URL builders — keep tree/blob/commit links consistent between
// the repo overview page and its sub-components.

export function buildMilestoneIssuesHref(owner: string, repo: string, id: number, state: 'open' | 'closed' | 'all'): string {
  const params = new URLSearchParams({ milestone: String(id) });
  if (state !== 'open') params.set('state', state);
  return `/${encodeURIComponent(owner)}/${encodeURIComponent(repo)}/issues?${params}`;
}

export function buildBranchComparisonHref(owner: string, repo: string, base = '', head = ''): string {
  const params = new URLSearchParams();
  if (base) params.set('base', base);
  if (head) params.set('head', head);
  const path = `/${encodeURIComponent(owner)}/${encodeURIComponent(repo)}/compare`;
  return params.size ? `${path}?${params}` : path;
}

export function buildWikiHistoryHref(owner: string, repo: string, title: string, revision?: number): string {
  const path = `/${encodeURIComponent(owner)}/${encodeURIComponent(repo)}/wiki/${encodeURIComponent(title)}/history`;
  return revision === undefined ? path : `${path}?revision=${revision}`;
}

/** Serialize ref/path into a query string (with leading '?' when non-empty). */
export function buildRepoQuery(ref: string, path: string): string {
  const params = new URLSearchParams();
  if (ref) params.set('ref', ref);
  if (path) params.set('path', path);
  const qs = params.toString();
  return qs ? `?${qs}` : '';
}

/** Link to the tree browser at the given ref/path. */
export function buildTreeHref(owner: string, repo: string, ref: string, path: string): string {
  return `/${owner}/${repo}${buildRepoQuery(ref, path)}`;
}

/** Link to a commit on the current ref. */
export function buildCommitHref(owner: string, repo: string, ref: string, sha: string): string {
  return `/${owner}/${repo}/commits/${sha}${buildRepoQuery(ref, '')}`;
}

/** URL-encode each path segment of a file path. */
export function encodeRepoPath(path: string): string {
  return path.split('/').map(encodeURIComponent).join('/');
}

/** Link to the blob viewer for a file, preserving the current ref. */
export function buildBlobHref(owner: string, repo: string, ref: string, filePath: string): string {
  return `/${owner}/${repo}/blob/${encodeRepoPath(filePath)}${buildRepoQuery(ref, '')}`;
}

/** A full object ID names an immutable revision in a browse URL. */
export function isCommitRef(ref: string): boolean {
  return /^(?:[0-9a-f]{40}|[0-9a-f]{64})$/i.test(ref);
}

export function isBranchBrowseRef(ref: string): boolean {
  return !ref.startsWith('refs/tags/') && !isCommitRef(ref);
}

export interface FileLineRange {
  start: number;
  end: number;
}

export function parseFileLineHash(hash: string): FileLineRange | null {
  const match = /^#L([1-9]\d*)(?:-L([1-9]\d*))?$/.exec(hash);
  if (!match) return null;
  const start = Number(match[1]);
  const end = Number(match[2] ?? match[1]);
  return Number.isSafeInteger(end) && end >= start ? { start, end } : null;
}

export function buildFileLineHash(range: FileLineRange): string {
  return range.start === range.end ? `#L${range.start}` : `#L${range.start}-L${range.end}`;
}

/** Resolve a Markdown document's relative links inside its repository revision. */
export function resolveRepoDocumentLink(
  href: string,
  owner: string,
  repo: string,
  ref: string,
  documentPath = '',
): string {
  if (!href || /^[#/\\?]|^[a-z][a-z\d+.-]*:/i.test(href)) return href;

  try {
    const directory = documentPath.split('/').slice(0, -1).map(encodeURIComponent).join('/');
    const origin = 'https://repository.invalid';
    const link = new URL(href, `${origin}/${directory ? directory + '/' : ''}`);
    if (link.origin !== origin) return href;
    const path = link.pathname.slice(1).split('/').map(decodeURIComponent).join('/');
    const destination = link.pathname.endsWith('/')
      ? buildTreeHref(owner, repo, ref, path.replace(/\/$/, ''))
      : buildBlobHref(owner, repo, ref, path);
    const target = new URL(destination, origin);
    for (const [key, value] of link.searchParams) {
      if (key !== 'ref' && key !== 'path') target.searchParams.append(key, value);
    }
    return `${target.pathname}${target.search}${link.hash}`;
  } catch {
    return href;
  }
}

export function buildArchiveApiPath(owner: string, repo: string, ref: string, format: 'zip' | 'tar.gz'): string {
  return `/repos/${encodeURIComponent(owner)}/${encodeURIComponent(repo)}/archive/${encodeURIComponent(ref)}.${format}`;
}

/** Link to the commit list, optionally limited to the history of a file or directory. */
export function buildHistoryHref(owner: string, repo: string, ref: string, path: string): string {
  return `/${owner}/${repo}/commits${buildRepoQuery(ref, path)}`;
}

/** Link to the in-browser file editor, preserving ref and blob sha. */
export function buildEditHref(
  owner: string,
  repo: string,
  ref: string,
  filePath: string,
  sha?: string
): string {
  const params = new URLSearchParams();
  if (sha) params.set('sha', sha);
  if (ref) params.set('ref', ref);
  const qs = params.toString();
  return `/${owner}/${repo}/edit/${encodeRepoPath(filePath)}${qs ? `?${qs}` : ''}`;
}
