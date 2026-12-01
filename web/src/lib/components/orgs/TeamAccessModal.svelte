<script lang="ts">
  import { orgs, repos, type RepoListEntry } from '$lib/api/client.svelte';
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import Modal from '$lib/components/Modal.svelte';
  import Pagination from '$lib/components/Pagination.svelte';
  import { createT } from '$lib/i18n';
  import type { OrgMember, OrganizationTeam, TeamMember } from '$lib/types/entities';
  import { toErrorMessage } from '$lib/utils/error';
  import { createLatest } from '$lib/utils/latest';

  let { org, team, members, onClose }: {
    org: string;
    team: OrganizationTeam;
    members: OrgMember[];
    onClose: () => void;
  } = $props();

  const t = createT();
  const PAGE_SIZE = 15;
  const accessLatest = createLatest();
  const reposLatest = createLatest();
  let teamMembers = $state<TeamMember[]>([]);
  let scope = $state<'all' | 'selected'>('all');
  let selectedRepos = $state<number[]>([]);
  let repoPage = $state(1);
  let totalRepos = $state(0);
  let repoOptions = $state<RepoListEntry[]>([]);
  let reposLoading = $state(false);
  let repoError = $state('');
  let addUserId = $state(0);
  let removeUserId = $state<number | null>(null);
  let busy = $state(false);
  let loading = $state(true);
  let loaded = $state(false);
  let error = $state('');
  let saved = $state(false);
  let availableMembers = $derived(members.filter((member) => !teamMembers.some((entry) => entry.user_id === member.user_id)));

  $effect(() => {
    void loadAccess(org, team.id);
    return accessLatest.invalidate;
  });

  $effect(() => {
    if (!loaded || scope !== 'selected') return;
    void loadRepoOptions(org, repoPage);
    return reposLatest.invalidate;
  });

  function memberLabel(userId: number) {
    return members.find((member) => member.user_id === userId)?.username ?? t('orgs.user_number', { id: userId });
  }

  async function loadAccess(name: string, teamId: number) {
    const current = accessLatest.begin();
    loading = true;
    error = '';
    try {
      const [teamMemberList, mapping] = await Promise.all([
        orgs.listTeamMembers(name, teamId),
        orgs.listTeamRepositories(name, teamId),
      ]);
      if (!current()) return;
      teamMembers = teamMemberList;
      selectedRepos = mapping.repo_ids;
      scope = selectedRepos.length ? 'selected' : 'all';
      loaded = true;
    } catch (e) {
      if (current()) error = toErrorMessage(e);
    } finally {
      if (current()) loading = false;
    }
  }

  async function loadRepoOptions(name: string, page: number) {
    const current = reposLatest.begin();
    reposLoading = true;
    repoError = '';
    try {
      const result = await repos.list(name, page, PAGE_SIZE);
      if (!current()) return;
      repoOptions = result.data;
      totalRepos = result.pagination?.total ?? result.data.length;
      if (page > 1 && !repoOptions.length) repoPage = 1;
    } catch (e) {
      if (current()) repoError = toErrorMessage(e);
    } finally {
      if (current()) reposLoading = false;
    }
  }

  async function updateMember(userId: number, remove: boolean) {
    if (busy || !userId) return;
    busy = true;
    error = '';
    try {
      if (remove) await orgs.removeTeamMember(org, team.id, userId);
      else await orgs.addTeamMember(org, team.id, userId);
      teamMembers = await orgs.listTeamMembers(org, team.id);
      addUserId = 0;
      removeUserId = null;
    } catch (e) {
      error = toErrorMessage(e);
    } finally {
      busy = false;
    }
  }

  async function saveScope() {
    if (busy || (scope === 'selected' && !selectedRepos.length)) return;
    busy = true;
    error = '';
    saved = false;
    try {
      const { repo_ids } = await orgs.setTeamRepositories(org, team.id, scope === 'all' ? [] : selectedRepos);
      selectedRepos = repo_ids;
      saved = true;
    } catch (e) {
      error = toErrorMessage(e);
    } finally {
      busy = false;
    }
  }

  function chooseRepository(id: number, selected: boolean) {
    saved = false;
    selectedRepos = selected ? [...selectedRepos, id] : selectedRepos.filter((repoId) => repoId !== id);
  }
</script>

<Modal open={true} title={t('orgs.manage_team_title', { team: team.name })} {onClose} {busy}>
  {#if error}<ErrorBanner message={error} />{/if}
  {#if loading}
    <p role="status">{t('common.loading')}</p>
  {:else if !loaded}
    <button type="button" class="btn-secondary" onclick={() => loadAccess(org, team.id)}>{t('common.retry')}</button>
  {:else}
    <section>
      <h3>{t('orgs.members', { count: teamMembers.length })}</h3>
      {#each teamMembers as member (member.user_id)}
        <div class="member-row">
          <span>{memberLabel(member.user_id)} <small>{t(`orgs.role.${member.role}`, member.role)}</small></span>
          {#if removeUserId === member.user_id}
            <span>{t('orgs.remove_member_prompt', { username: memberLabel(member.user_id) })}</span>
            <button type="button" class="btn-danger btn-sm" disabled={busy} onclick={() => updateMember(member.user_id, true)}>{t('orgs.remove_member')}</button>
            <button type="button" class="btn-secondary btn-sm" disabled={busy} onclick={() => { removeUserId = null; }}>{t('common.cancel')}</button>
          {:else}
            <button type="button" class="btn-secondary btn-sm" disabled={busy} onclick={() => { removeUserId = member.user_id; }}>{t('orgs.remove_member')}</button>
          {/if}
        </div>
      {:else}
        <p>{t('orgs.no_members')}</p>
      {/each}
      {#if availableMembers.length}
        <form class="member-row" onsubmit={(event) => { event.preventDefault(); void updateMember(addUserId, false); }}>
          <select aria-label={t('orgs.select_member')} bind:value={addUserId} disabled={busy}>
            <option value={0}>{t('orgs.select_member')}</option>
            {#each availableMembers as member (member.user_id)}
              <option value={member.user_id}>{memberLabel(member.user_id)}</option>
            {/each}
          </select>
          <button type="submit" class="btn-secondary" disabled={busy || !addUserId}>{t('orgs.add_member')}</button>
        </form>
      {/if}
    </section>
    {#if team.permission !== 'read'}
      <section class="repo-access">
        <h3>{t('orgs.repository_access')}</h3>
        <p>{t('orgs.repository_access_hint')}</p>
        <fieldset disabled={busy}>
          <legend>{t('orgs.repository_scope')}</legend>
          <label><input type="radio" bind:group={scope} value="all" onchange={() => { saved = false; }} /> {t('orgs.scope_all')}</label>
          <label><input type="radio" bind:group={scope} value="selected" onchange={() => { saved = false; }} /> {t('orgs.scope_selected')}</label>
          {#if scope === 'selected'}
            {#if repoError}
              <ErrorBanner message={repoError} />
              <button type="button" class="btn-secondary" onclick={() => loadRepoOptions(org, repoPage)}>{t('common.retry')}</button>
            {:else if reposLoading}
              <p role="status">{t('common.loading')}</p>
            {:else}
              {#each repoOptions as repository (repository.id)}
                <label><input type="checkbox" checked={selectedRepos.includes(repository.id)}
                  onchange={(event) => chooseRepository(repository.id, event.currentTarget.checked)} /> {repository.name}</label>
              {:else}
                <p>{t('orgs.no_repos')}</p>
              {/each}
              <Pagination total={totalRepos} page={repoPage} perPage={PAGE_SIZE} onPageChange={(next) => { repoPage = next; }} />
            {/if}
            <p>{t('orgs.selected_repo_count', { count: selectedRepos.length })}</p>
          {/if}
        </fieldset>
        <div class="member-row">
          <button type="button" class="btn-primary" disabled={busy || (scope === 'selected' && !selectedRepos.length)} onclick={saveScope}>{t('orgs.save_repository_scope')}</button>
          {#if saved}<span role="status">{t('orgs.repository_scope_saved')}</span>{/if}
        </div>
      </section>
    {/if}
  {/if}
</Modal>

<style>
  h3 { margin: 0 0 8px; font-size: 16px; }
  p, small { color: var(--text-secondary); }
  .member-row { display: flex; flex-wrap: wrap; align-items: center; gap: 8px; margin: 8px 0; }
  small { margin-inline-start: 4px; }
  .repo-access { border-top: 1px solid var(--border); margin-top: 16px; padding-top: 16px; }
  fieldset { border: 0; padding: 0; margin: 0 0 12px; min-width: 0; }
  legend { font-weight: 600; margin-bottom: 4px; }
  label { display: flex; align-items: center; gap: 6px; margin: 5px 0; overflow-wrap: anywhere; }
  input { width: auto; }
</style>
