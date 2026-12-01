<script lang="ts">
  import { toErrorMessage } from '$lib/utils/error';
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import LoadingState from '$lib/components/LoadingState.svelte';
  import { page } from '$app/state';
  import { repos } from '$lib/api/client.svelte';
  import type { RepoInfo } from '$lib/types/entities';
  import RepoInfoSection from '$lib/components/settings/RepoInfoSection.svelte';
  import TransferSection from '$lib/components/settings/TransferSection.svelte';
  import DangerZoneSection from '$lib/components/settings/DangerZoneSection.svelte';
  import { createT } from '$lib/i18n';
  import { createLatest } from '$lib/utils/latest';
  import { getRepoContext } from '$lib/stores/repoContext.svelte';
  import { toast } from '$lib/components/toast.svelte';

  const t = createT();
  const latest = createLatest();
  const repoContext = getRepoContext();

  const owner = $derived(page.params.owner!);
  const repo = $derived(page.params.repo!);

  let repository = $state<RepoInfo | null>(null);
  let loading = $state(true);
  let error = $state('');
  let saveError = $state('');
  let description = $state('');
  let isPrivate = $state(false);
  let defaultBranch = $state('');
  let branches = $state<string[]>([]);
  let savingSettings = $state(false);

  $effect(() => {
    void loadRepository();
  });

  let savingTemplate = $state(false);

  async function toggleTemplate(event: Event) {
    const target = event.currentTarget as HTMLInputElement;
    const next = target.checked;
    try {
      savingTemplate = true;
      saveError = '';
      await repos.setTemplate(owner, repo, next);
      await loadRepository();
    } catch (err) {
      // Put the checkbox back: the flag did not change on the server.
      target.checked = !next;
      saveError = toErrorMessage(err, t('errors.save_failed'));
    } finally {
      savingTemplate = false;
    }
  }

  function showRepository(value: RepoInfo) {
    repository = value;
    description = value.description ?? '';
    isPrivate = value.is_private;
    defaultBranch = value.default_branch;
    repoContext?.setRepoInfo(value);
  }

  async function saveSettings(event: SubmitEvent) {
    event.preventDefault();
    const version = repository?.settings_version;
    if (!version || savingSettings || savingTemplate) return;
    const reqOwner = owner;
    const reqRepo = repo;
    savingSettings = true;
    saveError = '';
    try {
      const updated = await repos.updateSettings(reqOwner, reqRepo, {
        expected_version: version,
        description: description || null,
        is_private: isPrivate,
        default_branch: defaultBranch,
      });
      if (reqOwner !== owner || reqRepo !== repo) return;
      showRepository(updated);
      toast.success(t('settings.repository_info.saved'));
    } catch (err) {
      if (reqOwner === owner && reqRepo === repo) {
        saveError = toErrorMessage(err, t('errors.save_failed'));
      }
    } finally {
      savingSettings = false;
    }
  }

  async function loadRepository() {
    const reqOwner = owner;
    const reqRepo = repo;
    const isCurrent = latest.begin();
    try {
      loading = true;
      error = '';
      const [response, branchList] = await Promise.all([
        repos.get(reqOwner, reqRepo),
        repos.branches(reqOwner, reqRepo).catch(() => []),
      ]);
      if (!isCurrent()) return;
      branches = branchList.map((branch) => branch.name);
      showRepository(response);
    } catch (err) {
      if (!isCurrent()) return;
      error = toErrorMessage(err, t('errors.load_failed'));
    } finally {
      if (isCurrent()) {
        loading = false;
      }
    }
  }
</script>

<svelte:head>
  <title>{t('settings.general')} · {owner}/{repo} · IronForge</title>
</svelte:head>

<div class="settings-page">
  <h1>{t('settings.general')}</h1>

  {#if loading}
    <LoadingState />
  {:else if error}
    <ErrorBanner message={error} />
  {:else if repository}
    {#if saveError}<ErrorBanner message={saveError} />{/if}
    <section class="section surface">
    <h2>{t('settings.template.title')}</h2>
    <label class="toggle-row">
      <input
        type="checkbox"
        checked={repository?.is_template ?? false}
        disabled={savingTemplate || savingSettings}
        onchange={toggleTemplate}
      />
      <span>
        <strong>{t('settings.template.enable')}</strong>
        <span class="hint">{t('settings.template.hint')}</span>
      </span>
    </label>
  </section>

    {#if repository.settings_version}
      <section class="section surface">
        <h2>{t('settings.repository_info.title')}</h2>
        <form class="repository-form" onsubmit={saveSettings}>
          <label>
            {t('settings.repository_info.description')}
            <textarea bind:value={description} rows="3" disabled={savingSettings}></textarea>
          </label>
          <label>
            {t('settings.repository_info.visibility')}
            <select value={isPrivate ? 'private' : 'public'}
              onchange={(event) => { isPrivate = event.currentTarget.value === 'private'; }} disabled={savingSettings}>
              <option value="public">{t('settings.repository_info.public')}</option>
              <option value="private">{t('settings.repository_info.private')}</option>
            </select>
          </label>
          <label>
            {t('settings.repository_info.default_branch')}
            <select value={defaultBranch}
              onchange={(event) => { defaultBranch = event.currentTarget.value; }} disabled={savingSettings || !branches.length}>
              {#if !branches.includes(repository.default_branch)}
                <option value={repository.default_branch}>{repository.default_branch}</option>
              {/if}
              {#each branches as branch (branch)}
                <option value={branch}>{branch}</option>
              {/each}
            </select>
          </label>
          <button type="submit" class="btn-primary" disabled={savingSettings || savingTemplate}>
            {savingSettings ? t('common.loading') : t('common.save')}
          </button>
        </form>
      </section>
    {:else}
      <RepoInfoSection {repository} />
    {/if}
    <TransferSection {owner} {repo} />
    <DangerZoneSection {owner} {repo} />
  {/if}
</div>

<style>
  .settings-page {
    max-width: 800px;
  }

  h1 {
    margin-bottom: 2rem;
    color: var(--text-primary);
  }

  .toggle-row { display: flex; align-items: flex-start; gap: 10px; font-size: 14px; cursor: pointer; }
  .toggle-row input[type='checkbox'] { width: 18px; height: 18px; margin-top: 2px; }
  .toggle-row .hint { display: block; font-size: 12px; opacity: 0.75; margin-top: 2px; }
  .repository-form { display: grid; gap: 12px; }
  .repository-form label { display: grid; gap: 4px; font-size: 13px; }
  .repository-form button { justify-self: start; }
</style>
