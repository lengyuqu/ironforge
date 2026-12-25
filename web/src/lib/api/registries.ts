import { qs, request, withApiBase } from './_base.svelte';

/** A publisher's claim, never a verified statement about who controls the name. */
export const USER_CONTENT = 'user_content';

export interface RegistryPublisher {
  kind: string;
  username: string;
  display_name?: string | null;
}

/** One entry of the cross-repository discovery page. */
export interface RegistryEntry {
  owner: string;
  repo: string;
  name: string;
  description: string;
  latest_version: string;
  content_digest?: string;
  archive_digest?: string;
  digest?: string;
  source_verified?: boolean;
  ownership?: string;
  publisher?: RegistryPublisher | null;
  updated_at: string;
  origin: string;
}

export interface RegistryPage {
  entries: RegistryEntry[];
  next_cursor?: string | null;
}

export interface SkillSummary {
  name: string;
  description: string;
  latest_version?: string | null;
  version_count: number;
  updated_at: string;
  origin: string;
}

export interface SkillVersionSummary {
  version: string;
  content_digest?: string | null;
  archive_digest?: string | null;
  commit?: string | null;
  yanked: boolean;
  created_at: string;
}

export interface SkillDetail {
  name: string;
  description: string;
  latest_version?: string | null;
  versions: SkillVersionSummary[];
  origin: string;
}

export interface SkillFileEntry {
  path: string;
  size: number;
  sha256: string;
  executable: boolean;
}

export interface SkillVersionManifest {
  name: string;
  version: string;
  description: string;
  frontmatter: Record<string, unknown>;
  files: SkillFileEntry[];
  content_digest: string;
  archive_digest: string;
  unpacked_size: number;
  /** Where the version came from (rg-core SkillSource). */
  source: {
    /** "server": the registry built the bundle from the commit itself. */
    built_by: string;
    repo_id: number;
    /** The ref the publisher named, verbatim; only `commit` is authoritative. */
    git_ref: string;
    commit: string;
    /** Directory in the tree the skill was built from ("" = repository root). */
    path: string;
  };
  source_verified: boolean;
  yanked: boolean;
  created_at: string;
  origin: string;
}

export interface SkillTextFile {
  path: string;
  /** The file text; the server field is `content`. */
  content: string;
  size: number;
  sha256: string;
  content_digest: string;
  origin: string;
}

/** A constraint resolved to one exact, non-yanked version. */
export interface ResolvedSkill {
  name: string;
  constraint: string;
  version: string;
  content_digest: string;
  archive_digest: string;
  commit: string;
  yanked: boolean;
}

export interface ResolvedMcpServer {
  name: string;
  constraint: string;
  version: string;
  digest: string;
  yanked: boolean;
}

export interface SkillPublishOutcome {
  name: string;
  version: string;
  content_digest: string;
  archive_digest: string;
  commit: string;
  existing: boolean;
  package_id: number;
  version_id: number;
}

export interface McpServerSummary {
  name: string;
  description: string;
  latest_version?: string | null;
  version_count: number;
  updated_at: string;
  ownership: string;
  origin: string;
}

export interface McpVersionSummary {
  version: string;
  digest?: string | null;
  yanked: boolean;
  created_at: string;
}

export interface McpServerDetail {
  name: string;
  description: string;
  latest_version?: string | null;
  versions: McpVersionSummary[];
  ownership: string;
  origin: string;
}

export interface McpVersionManifest {
  name: string;
  version: string;
  description: string;
  manifest: Record<string, unknown>;
  digest: string;
  size: number;
  declared_schema?: string | null;
  endpoints?: Record<string, unknown> | null;
  ownership: string;
  yanked: boolean;
  created_at: string;
  origin: string;
}

export interface McpPublishOutcome {
  name: string;
  version: string;
  digest: string;
  existing: boolean;
  ownership: string;
}

/** The archive route, relative to the API base. */
function registryArchivePath(
  owner: string,
  repo: string,
  skill: string,
  version: string,
): string {
  return `/repos/${owner}/${repo}/skills/${encodeURIComponent(skill)}/versions/${encodeURIComponent(version)}/archive`;
}

/** Cross-repository discovery of published skills. */
export const skillRegistry = {
  discover: (params: { q?: string; limit?: number; cursor?: string } = {}) =>
    request<RegistryPage>(
      `/skills${qs({ q: params.q, limit: params.limit, cursor: params.cursor })}`,
    ),
  list: (owner: string, repo: string) =>
    request<{ skills: SkillSummary[] }>(`/repos/${owner}/${repo}/skills`),
  get: (owner: string, repo: string, skill: string) =>
    request<SkillDetail>(`/repos/${owner}/${repo}/skills/${encodeURIComponent(skill)}`),
  version: (owner: string, repo: string, skill: string, version: string) =>
    request<SkillVersionManifest>(
      `/repos/${owner}/${repo}/skills/${encodeURIComponent(skill)}/versions/${encodeURIComponent(version)}`,
    ),
  content: (owner: string, repo: string, skill: string, version: string) =>
    request<SkillTextFile>(
      `/repos/${owner}/${repo}/skills/${encodeURIComponent(skill)}/versions/${encodeURIComponent(version)}/content`,
    ),
  file: (owner: string, repo: string, skill: string, version: string, path: string) =>
    request<SkillTextFile>(
      // Each segment is encoded on its own: a bundle path is many segments and
      // an unencoded `#` or space would truncate the route.
      `/repos/${owner}/${repo}/skills/${encodeURIComponent(skill)}/versions/${encodeURIComponent(version)}/files/${path
        .split('/')
        .map(encodeURIComponent)
        .join('/')}`,
    ),
  /** Resolve a semantic-version constraint to one exact, non-yanked version. */
  resolve: (owner: string, repo: string, skill: string, constraint: string) =>
    request<ResolvedSkill>(
      `/repos/${owner}/${repo}/skills/${encodeURIComponent(skill)}/resolve${qs({ constraint })}`,
    ),
  /**
   * The bundle download. Goes through `withApiBase`: a plain `/repos/…` path
   * drops the `/api/v1` prefix (and any configured `VITE_API_BASE`), so the
   * link 404'd against the SPA fallback instead of downloading anything.
   */
  archiveUrl: (owner: string, repo: string, skill: string, version: string) =>
    withApiBase(registryArchivePath(owner, repo, skill, version)),
  /** The same path without the API base, for `downloadApiFile`, which adds it. */
  archivePath: (owner: string, repo: string, skill: string, version: string) =>
    registryArchivePath(owner, repo, skill, version),
  publish: (owner: string, repo: string, body: { path?: string; ref: string; version?: string }) =>
    request<SkillPublishOutcome>(`/repos/${owner}/${repo}/skills/publish`, {
      method: 'POST',
      body: JSON.stringify({
        path: body.path ?? '',
        ref: body.ref,
        ...(body.version ? { version: body.version } : {}),
      }),
    }),
};

/** Cross-repository discovery of published MCP server manifests. */
export const mcpRegistry = {
  discover: (params: { q?: string; limit?: number; cursor?: string } = {}) =>
    request<RegistryPage>(
      `/mcp-servers${qs({ q: params.q, limit: params.limit, cursor: params.cursor })}`,
    ),
  list: (owner: string, repo: string) =>
    request<{ servers: McpServerSummary[] }>(`/repos/${owner}/${repo}/mcp-servers`),
  get: (owner: string, repo: string, name: string) => {
    const [namespace, server] = splitName(name);
    return request<McpServerDetail>(
      `/repos/${owner}/${repo}/mcp-servers/${encodeURIComponent(namespace)}/${encodeURIComponent(server)}`,
    );
  },
  version: (owner: string, repo: string, name: string, version: string) => {
    const [namespace, server] = splitName(name);
    return request<McpVersionManifest>(
      `/repos/${owner}/${repo}/mcp-servers/${encodeURIComponent(namespace)}/${encodeURIComponent(server)}/versions/${encodeURIComponent(version)}`,
    );
  },
  /** Resolve a semantic-version constraint to one exact, non-yanked version. */
  resolve: (owner: string, repo: string, name: string, constraint: string) => {
    const [namespace, server] = splitName(name);
    return request<ResolvedMcpServer>(
      `/repos/${owner}/${repo}/mcp-servers/${encodeURIComponent(namespace)}/${encodeURIComponent(server)}/resolve${qs({ constraint })}`,
    );
  },
  publish: (owner: string, repo: string, manifest: unknown) =>
    request<McpPublishOutcome>(`/repos/${owner}/${repo}/mcp-servers`, {
      method: 'POST',
      body: JSON.stringify({ server: manifest }),
    }),
};

/** A server is named `namespace/server`; a bare name is its own namespace. */
export function splitName(name: string): [string, string] {
  const index = name.indexOf('/');
  return index < 0 ? [name, name] : [name.slice(0, index), name.slice(index + 1)];
}
