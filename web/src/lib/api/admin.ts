import { request, qs, type PaginatedResponse, type RequestOptions } from './_base.svelte';

export interface AdminUser {
  id: number;
  username: string;
  email: string;
  display_name: string | null;
  avatar_url: string | null;
  bio: string | null;
  is_admin: boolean;
  is_active: boolean;
  auth_provider: string;
  last_login_at: string | null;
  login_attempts: number;
  locked_until: string | null;
  created_at: string;
}

export interface AdminOrg {
  id: number;
  name: string;
  display_name: string | null;
  description: string | null;
  owner_id: number;
  visibility: string;
  created_at: string;
  updated_at: string;
}

export interface AdminRepository {
  id: number;
  name: string;
  namespace: string | null;
  owner_id: number;
  org_id: number | null;
  is_private: boolean;
  default_branch: string;
  updated_at: string;
}

interface AdminRepositoryQuery {
  q?: string;
  visibility?: 'public' | 'private';
  page?: number;
  per_page?: number;
}

export interface AdminPackageEntry {
  kind: 'package' | 'container';
  id: number;
  name: string;
  version: string;
  format: string;
  namespace: string | null;
  repository: string;
  is_private: boolean;
  registry_enabled: boolean;
  is_yanked: boolean;
  published_at: string;
}

interface AdminPackageQuery {
  q?: string;
  format?: string;
  page?: number;
  per_page?: number;
}

export interface UpdateUserData {
  display_name?: string | null;
  bio?: string | null;
  is_admin?: boolean;
  is_active?: boolean;
}

export interface CreateUserData {
  username: string;
  email: string;
  password: string;
}

export interface AuditLogEntry {
  id: number;
  user_id: number | null;
  username: string | null;
  on_behalf_of_user_id?: number | null;
  user_ref?: {
    kind: 'human' | 'agent';
    owner_id: number | null;
    owner_username: string | null;
  } | null;
  action: string;
  resource_type: string | null;
  resource_id: number | null;
  resource_name: string | null;
  ip_address: string | null;
  details: string | null;
  created_at: string;
}

export interface AuditLogResponse {
  total: number;
  page: number;
  per_page: number;
  logs: AuditLogEntry[];
}

export interface AuditLogQuery {
  page?: number;
  per_page?: number;
  user_id?: number | string;
  on_behalf_of_user_id?: number | string;
  action?: string;
  resource_type?: string;
  start_time?: string;
  end_time?: string;
}

export interface LoginAttemptEntry {
  id: number;
  user_id: number | null;
  username: string;
  auth_provider: string;
  ip_address: string | null;
  user_agent: string | null;
  success: boolean;
  failure_reason: string | null;
  created_at: string;
}

export interface LoginAttemptResponse {
  total: number;
  page: number;
  per_page: number;
  attempts: LoginAttemptEntry[];
}

export interface LoginAttemptQuery {
  page?: number;
  per_page?: number;
  username?: string;
  auth_provider?: string;
  success?: boolean;
  start_time?: string;
  end_time?: string;
}

export interface AdminSettings {
  maintenance_mode: boolean;
  banner_message: string | null;
  banner_type: 'info' | 'warning' | 'error';
}

export interface AdminSsoProvider {
  id: number;
  name: string;
  slug: string;
  provider_type: string;
  client_id: string | null;
  discovery_url: string | null;
  scopes: string | null;
  ldap_host: string | null;
  ldap_port: number | null;
  ldap_bind_dn: string | null;
  ldap_base_dn: string | null;
  ldap_user_filter: string | null;
  /** LDAP group -> team sync; all three are null when it is switched off. */
  ldap_group_base_dn: string | null;
  ldap_group_filter: string | null;
  ldap_group_team_org_id: number | null;
  enabled: boolean;
  icon_url: string | null;
  created_at: string;
  updated_at: string;
}

/** Body of the dedicated group-sync endpoint. All three go together. */
export interface LdapGroupSyncPayload {
  base_dn: string | null;
  filter: string | null;
  team_org_id: number | null;
}

export interface SsoProviderPayload {
  name: string;
  slug: string;
  provider_type?: string;
  client_id?: string;
  client_secret?: string;
  discovery_url?: string;
  scopes?: string;
  ldap_host?: string;
  ldap_port?: number;
  ldap_bind_dn?: string;
  ldap_bind_password?: string;
  ldap_base_dn?: string;
  ldap_user_filter?: string;
  enabled?: boolean;
  icon_url?: string;
}

/** Collaboration records a user deletion would remove (point-in-time). */
export interface UserCollaborationImpact {
  user_id: number;
  sessions_removed: number;
  owned_tasks_removed: number;
  removed_with_owned_tasks: {
    sessions: number;
    tasks: number;
    messages: number;
    handoffs: number;
    takeovers: number;
    questions: number;
    answers: number;
    work_packages: number;
  };
  messages_in_other_tasks_removed: number;
  deletion_semantics: string;
  retention_policy: string;
  as_of: string;
}
export const admin = {
  listUsers: (page?: number, perPage?: number) =>
    request<PaginatedResponse<AdminUser>>(`/admin/users${qs({ page, per_page: perPage })}`),
  createUser: (data: CreateUserData) =>
    request<AdminUser>('/admin/users', {
      method: 'POST',
      body: JSON.stringify(data),
    }),
  getUser: (id: number) =>
    request<AdminUser>(`/admin/users/${id}`),
  updateUser: (id: number, data: UpdateUserData) =>
    request<AdminUser>(`/admin/users/${id}`, {
      method: 'PATCH',
      body: JSON.stringify(data),
    }),
  unlockUser: (id: number) =>
    request<AdminUser>(`/admin/users/${id}/unlock`, { method: 'POST' }),
  deleteUser: (id: number) =>
    request<{ deleted: boolean }>(`/admin/users/${id}`, { method: 'DELETE' }),
  /** What deleting this account removes from the collaboration records. */
  userCollaborationImpact: (id: number) =>
    request<UserCollaborationImpact>(`/admin/users/${id}/collaboration-impact`),
  listOrgs: (page?: number, perPage?: number) =>
    request<PaginatedResponse<AdminOrg>>(`/admin/orgs${qs({ page, per_page: perPage })}`),
  getOrg: (name: string) =>
    request<AdminOrg>(`/admin/orgs/${name}`),
  deleteOrg: (name: string) =>
    request<{ deleted: boolean }>(`/admin/orgs/${name}`, { method: 'DELETE' }),
  listRepositories: (query: AdminRepositoryQuery, options?: RequestOptions) =>
    request<PaginatedResponse<AdminRepository>>(`/admin/repos${qs({ ...query })}`, options),
  listPackageInventory: (query: AdminPackageQuery, options?: RequestOptions) =>
    request<PaginatedResponse<AdminPackageEntry>>(`/admin/packages${qs({ ...query })}`, options),
  listAuditLogs: (query?: AuditLogQuery, options?: RequestOptions) =>
    request<AuditLogResponse>(`/admin/audit/logs${qs({
      page: query?.page,
      per_page: query?.per_page,
      user_id: query?.user_id,
      on_behalf_of_user_id: query?.on_behalf_of_user_id,
      action: query?.action,
      resource_type: query?.resource_type,
      start_time: query?.start_time,
      end_time: query?.end_time,
    })}`, options),
  getAuditLog: (id: number) =>
    request<AuditLogEntry>(`/admin/audit/logs/${id}`),
  listLoginAttempts: (query?: LoginAttemptQuery, options?: RequestOptions) =>
    request<LoginAttemptResponse>(`/admin/login-attempts${qs({
      page: query?.page,
      per_page: query?.per_page,
      username: query?.username,
      auth_provider: query?.auth_provider,
      success: query?.success,
      start_time: query?.start_time,
      end_time: query?.end_time,
    })}`, options),
  getSettings: (options?: RequestOptions) =>
    request<AdminSettings>('/admin/settings', options),
  updateSettings: (payload: Partial<AdminSettings>) =>
    request<AdminSettings>('/admin/settings', {
      method: 'PATCH',
      body: JSON.stringify(payload),
    }),
  listSsoProviders: (options?: RequestOptions) =>
    request<AdminSsoProvider[]>('/admin/sso/providers', options),
  createSsoProvider: (payload: SsoProviderPayload) =>
    request<AdminSsoProvider>('/admin/sso/providers', {
      method: 'POST',
      body: JSON.stringify(payload),
    }),
  updateSsoProvider: (id: number, payload: SsoProviderPayload) =>
    request<AdminSsoProvider>(`/admin/sso/providers/${id}`, {
      method: 'PATCH',
      body: JSON.stringify(payload),
    }),
  deleteSsoProvider: (id: number) =>
    request<{ deleted: boolean }>(`/admin/sso/providers/${id}`, { method: 'DELETE' }),
  testSsoProvider: (id: number) =>
    request<{ ok: boolean; message: string }>(`/admin/sso/providers/${id}/test`, {
      method: 'POST',
    }),
  /**
   * Configure the LDAP group -> team mapping. Separate from `updateSsoProvider`
   * on purpose: editing a bind password must not be able to clear it.
   */
  setLdapGroupSync: (id: number, payload: LdapGroupSyncPayload) =>
    request<{
      id: number;
      ldap_group_base_dn: string | null;
      ldap_group_filter: string | null;
      ldap_group_team_org_id: number | null;
    }>(`/admin/sso/providers/${id}/ldap-group-sync`, {
      method: 'PUT',
      body: JSON.stringify(payload),
    }),
};
