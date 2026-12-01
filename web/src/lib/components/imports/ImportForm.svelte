<script lang="ts">
  import { imports, type StartImportPayload } from '$lib/api/client.svelte';
  import { toast } from '$lib/components/toast.svelte';
  import { toErrorMessage } from '$lib/utils/error';
  import { createT } from '$lib/i18n';
  import type { Organization } from '$lib/types/entities';

  const t = createT();
  const MANUAL_OWNER = ':manual';

  let {
    initialOwner = '',
    organizations = [],
    preferredOwner = '',
    onStarted,
  }: {
    initialOwner?: string;
    organizations?: Pick<Organization, 'name' | 'display_name'>[];
    preferredOwner?: string;
    onStarted: () => void | Promise<void>;
  } = $props();

  let platform = $state<StartImportPayload['platform']>('github');
  let sourceUrl = $state('');
  let ownerChoice = $state<string | null>(null);
  let manualOwner = $state('');
  let availableOrganizations = $derived(organizations.filter((org) => org.name !== initialOwner));
  let selectedOwner = $derived(ownerChoice ?? (
    availableOrganizations.some((org) => org.name === preferredOwner) ? preferredOwner : initialOwner
  ));
  let targetOwner = $derived(selectedOwner === MANUAL_OWNER ? manualOwner.trim() : selectedOwner);
  let targetName = $state('');
  let authToken = $state('');
  let importRepo = $state(true);
  let importIssues = $state(true);
  let importPullRequests = $state(true);
  let importWiki = $state(false);
  let importReleases = $state(true);
  let importLabels = $state(true);
  let importMilestones = $state(true);
  let submitting = $state(false);

  const supportsExtendedMetadata = $derived(platform === 'github' || platform === 'gitlab' || platform === 'gitea');
  const supportsMetadata = $derived(supportsExtendedMetadata || platform === 'cnb');
  const supportsWiki = $derived(platform === 'gitlab');

  function sourcePlaceholder(): string {
    switch (platform) {
      case 'gitlab':
        return 'https://gitlab.com/example/project';
      case 'gitea':
        return 'https://gitea.example.com/example/project.git';
      case 'cnb':
        return 'https://cnb.cool/example/project';
      case 'git':
        return 'https://git.example.com/example/project.git';
      default:
        return 'https://github.com/example/project';
    }
  }

  $effect(() => {
    if (!supportsMetadata) {
      importIssues = false;
      importPullRequests = false;
      importLabels = false;
    }
    if (!supportsWiki) importWiki = false;
    if (!supportsExtendedMetadata) {
      importReleases = false;
      importMilestones = false;
    }
  });

  async function startImport(e: Event) {
    e.preventDefault();
    if (submitting || !sourceUrl.trim() || !targetOwner) return;

    const payload: StartImportPayload = {
      platform,
      source_url: sourceUrl.trim(),
      target_owner: targetOwner,
      import_repo: importRepo,
      import_issues: importIssues,
      import_pull_requests: importPullRequests,
      import_wiki: importWiki,
      import_releases: importReleases,
      import_labels: importLabels,
      import_milestones: importMilestones,
    };

    if (targetName.trim()) payload.target_name = targetName.trim();
    if (authToken.trim()) payload.auth_token = authToken.trim();

    submitting = true;
    try {
      await imports.start(payload);
      sourceUrl = '';
      targetName = '';
      authToken = '';
      toast.success(t('imports.queued'));
      await onStarted();
    } catch (e) {
      toast.error(toErrorMessage(e, t('errors.start_failed')));
    } finally {
      submitting = false;
    }
  }
</script>

<form class="import-form" onsubmit={startImport}>
  <label>
    {t('imports.platform')}
    <select
      value={platform}
      onchange={(event) => { platform = event.currentTarget.value as StartImportPayload['platform']; }}
    >
      <option value="github">GitHub</option>
      <option value="gitlab">GitLab</option>
      <option value="gitea">Gitea</option>
      <option value="cnb">CNB</option>
      <option value="git">Git</option>
    </select>
  </label>

  <label class="wide">
    {t('imports.source_url')}
    <input type="url" bind:value={sourceUrl} placeholder={sourcePlaceholder()} required />
  </label>

  <label>
    {t('imports.target_owner')}
    <select
      value={selectedOwner}
      onchange={(event) => { ownerChoice = event.currentTarget.value; }}
      required
    >
      {#if initialOwner}
        <option value={initialOwner}>{t('imports.owner_personal', { username: initialOwner })}</option>
      {/if}
      {#if availableOrganizations.length}
        <optgroup label={t('orgs.title')}>
          {#each availableOrganizations as organization (organization.name)}
            <option value={organization.name}>
              {organization.display_name ? `${organization.display_name} (@${organization.name})` : organization.name}
            </option>
          {/each}
        </optgroup>
      {/if}
      <option value={MANUAL_OWNER}>{t('imports.owner_other')}</option>
    </select>
  </label>

  <label>
    {t('imports.target_repo')}
    <input type="text" bind:value={targetName} placeholder={t('imports.target_repo_placeholder')} />
  </label>

  {#if selectedOwner === MANUAL_OWNER}
    <label class="wide">
      {t('imports.owner_manual')}
      <input type="text" bind:value={manualOwner} required />
    </label>
  {/if}

  <label class="wide">
    {t('imports.source_token')}
    <input type="password" bind:value={authToken} autocomplete="off" placeholder={platform === 'cnb' ? t('imports.cnb_token_placeholder') : t('imports.token_placeholder')} />
  </label>

  <fieldset class="wide options">
    <legend>{t('imports.content')}</legend>
    <label><input type="checkbox" bind:checked={importRepo} /> {t('imports.content_repo')}</label>
    <label><input type="checkbox" bind:checked={importIssues} disabled={!supportsMetadata} /> {t('imports.content_issues')}</label>
    <label><input type="checkbox" bind:checked={importPullRequests} disabled={!supportsMetadata} /> {t('imports.content_pulls')}</label>
    <label><input type="checkbox" bind:checked={importWiki} disabled={!supportsWiki} /> {t('imports.content_wiki')}</label>
    <label><input type="checkbox" bind:checked={importReleases} disabled={!supportsExtendedMetadata} /> {t('imports.content_releases')}</label>
    <label><input type="checkbox" bind:checked={importLabels} disabled={!supportsMetadata} /> {t('imports.content_labels')}</label>
    <label><input type="checkbox" bind:checked={importMilestones} disabled={!supportsExtendedMetadata} /> {t('imports.content_milestones')}</label>
  </fieldset>

  <div class="actions wide">
    <button class="btn-primary" type="submit" disabled={submitting || !sourceUrl.trim() || !targetOwner}>
      {submitting ? t('imports.starting') : t('imports.start')}
    </button>
  </div>
</form>

<style>
  .import-form {
    display: grid;
    grid-template-columns: repeat(2, minmax(0, 1fr));
    gap: 14px;
  }

  label {
    display: flex;
    flex-direction: column;
    gap: 6px;
    color: var(--text-secondary);
    font-size: 13px;
    font-weight: 600;
  }

  input,
  select {
    min-width: 0;
  }

  .wide {
    grid-column: 1 / -1;
  }

  .options {
    display: flex;
    flex-wrap: wrap;
    gap: 10px 18px;
    margin: 0;
    padding: 12px;
    border: 1px solid var(--border);
    border-radius: 6px;
  }

  .options legend {
    color: var(--text-secondary);
    font-size: 13px;
    font-weight: 600;
    padding: 0 4px;
  }

  .options label {
    flex-direction: row;
    align-items: center;
    font-weight: 500;
  }

  .actions {
    display: flex;
    justify-content: flex-end;
  }

  button:disabled {
    opacity: 0.6;
    cursor: not-allowed;
  }

  @media (max-width: 720px) {
    .import-form {
      display: block;
    }

    .import-form label,
    .options,
    .actions {
      margin-top: 12px;
    }
  }
</style>
