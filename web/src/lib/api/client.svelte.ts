// Re-export for backward compatibility — many route files import these from client.
export { API_BASE, getToken, setToken, type PaginationMeta, type PaginatedResponse } from './_base.svelte';
export { connectJobLogWebSocket, disconnectJobLogWebSocket, connectNotificationWebSocket, disconnectNotificationWebSocket, type NotificationWsEvent, type JobLogEventData } from './websockets';
export { repos, type RepoListEntry } from './repos';
export {
  packages,
  type PackageSummaryResponse,
  type PackageVersionResponse,
  type PackageDetailResponse,
} from './packages';
export { runners, type RegisterRunnerResponse, type RunnerListItem } from './runners';
export { timeTracking } from './timeTracking';
export { boards } from './boards';
export { search, type SearchResponse, type SearchResult } from './search';
export {
  aiRepo,
  type AiIndexReport,
  type AiRepoMap,
  type AiRepoSummary,
  type AiIssueSummary,
  type AiPrSummary,
  type AiTreeEntry,
  type AiTreeResponse,
  type AiMapDirectory,
  type AiMapFile,
  type AiMapItem,
  type AiSymbolItem,
  type AiSymbolsResponse,
} from './aiRepo';
export { auth, type AuthLoginResponse, type PublicSsoProvider } from './auth';
export { type LinkedSsoAccount } from './auth';
export { attachments, type Attachment, type AttachmentTarget } from './attachments';
export { releases, type ReleaseAsset } from './releases';
export {
  issues,
  type ReactionSummary,
  type IssueTemplate,
  type IssueConfig,
} from './issues';
export { pulls, reviews } from './pulls';
export { pipelines } from './pipelines';
export { artifacts } from './artifacts';
export { wiki } from './wiki';
export { collaborators } from './collaborators';
export { labels } from './labels';
export { notifications, type NotificationItem } from './notifications';
export { orgs } from './orgs';
export { branchProtections, type BranchProtectionPayload, type BranchProtectionRule } from './branchProtections';
export { mirrors, type MirrorPayload, type RepositoryMirror } from './mirrors';
export { imports, type ImportTask, type StartImportPayload } from './imports';
export { milestones, type CreateMilestoneInput, type Milestone, type UpdateMilestoneInput } from './milestones';
export { tokens, type AccessToken, type CreatedToken } from './tokens';
export { agents, type AgentInfo } from './agents';
export { agentDrafts, type DraftNamespace } from './agentDrafts';
export {
  skillRegistry,
  mcpRegistry,
  splitName,
  USER_CONTENT,
  type RegistryEntry,
  type RegistryPage,
  type RegistryPublisher,
  type SkillSummary,
  type SkillDetail,
  type SkillVersionSummary,
  type SkillVersionManifest,
  type SkillTextFile,
  type SkillPublishOutcome,
  type ResolvedSkill,
  type ResolvedMcpServer,
  type McpServerSummary,
  type McpServerDetail,
  type McpVersionSummary,
  type McpVersionManifest,
  type McpPublishOutcome,
} from './registries';
export { sshKeys, type SshKey } from './sshKeys';
export { deployKeys, type DeployKey } from './deployKeys';
export { ciSecrets, type CiSecret } from './ciSecrets';
export { tagProtections, type TagProtection } from './tagProtections';
export { ciEnvironments, type CiEnvironment, type CiEnvironmentPayload } from './ciEnvironments';
export { ciRetention, type CiRetentionPolicy, type CiCleanupResult } from './ciRetention';
export { mfa, type MfaBackupStatus, type MfaEnableResponse, type MfaSetupResponse } from './mfa';
export {
  admin,
  type AdminOrg,
  type AdminSettings,
  type AdminSsoProvider,
  type AdminUser,
  type AuditLogEntry,
  type AuditLogQuery,
  type AuditLogResponse,
  type LoginAttemptEntry,
  type LoginAttemptQuery,
  type LoginAttemptResponse,
  type LdapGroupSyncPayload,
  type SsoProviderPayload,
  type UpdateUserData,
  type UserCollaborationImpact,
} from './admin';
