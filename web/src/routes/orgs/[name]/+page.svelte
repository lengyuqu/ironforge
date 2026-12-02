<script lang="ts">
  import { toErrorMessage } from '$lib/utils/error';
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import LoadingState from '$lib/components/LoadingState.svelte';
  import EmptyState from '$lib/components/EmptyState.svelte';
  import Pagination from '$lib/components/Pagination.svelte';
  import OrgSettingsModal from '$lib/components/orgs/OrgSettingsModal.svelte';
  import TeamAccessModal from '$lib/components/orgs/TeamAccessModal.svelte';
  import CreateRepoForm from '$lib/components/dashboard/CreateRepoForm.svelte';
  import { goto } from '$app/navigation';
  import { page } from '$app/state';
  import { orgs, repos, type RepoListEntry } from '$lib/api/client.svelte';
  import type { OrganizationDetails, OrganizationTeam, OrgMember } from '$lib/types/entities';
  import { createT, formatDate } from '$lib/i18n';
  import { createLatest } from '$lib/utils/latest';
  import { buildQueryHref, readPageParam } from '$lib/utils/urlQuery';
  import { getUser } from '$lib/stores/auth.svelte';

  const t = createT();
  const PER_PAGE = 20;

  let orgName = $derived(page.params.name!);
  let currentPage = $derived(readPageParam(page.url));

  let org = $state<OrganizationDetails | null>(null);
  let showSettings = $state(false);
  let showCreateRepo = $state(false);
  let teams = $state<OrganizationTeam[]>([]);
  let members = $state<OrgMember[]>([]);
  let orgRepos = $state<RepoListEntry[]>([]);
  let totalRepos = $state(0);
  let loading = $state(true);
  let reposLoading = $state(true);
  let error = $state('');
  let newTeamName = $state('');
  let newTeamPermission = $state('read');
  let editingTeam = $state<OrganizationTeam | null>(null);
  let newMember = $state('');
  let newMemberRole = $state('member');
  let addingMember = $state(false);
  let creatingTeam = $state(false);
  let user = $derived(getUser());
  let canCreateRepo = $derived(members.some((member) => member.user_id === user?.id));

  const orgLatest = createLatest();
  const reposLatest = createLatest();

  $effect(() => {
    void loadOrg();
  });

  $effect(() => {
    void loadRepos();
  });

  async function loadOrg() {
    const name = orgName;
    const isCurrent = orgLatest.begin();
    loading = true;
    error = '';
    org = null;
    showSettings = false;
    showCreateRepo = false;
    editingTeam = null;
    members = [];
    teams = [];
    try {
      const orgData = await orgs.get(name);
      if (!isCurrent()) return;
      const [memberList, teamList] = await Promise.all([
        orgs.listMembers(name),
        orgs.listTeams(name),
      ]);
      if (!isCurrent()) return;
      org = orgData;
      members = memberList;
      teams = teamList;
    } catch (e) {
      if (!isCurrent()) return;
      error = toErrorMessage(e, t('errors.load_failed'));
    } finally {
      if (isCurrent()) {
        loading = false;
      }
    }
  }

  async function loadRepos() {
    const name = orgName;
    const reqPage = currentPage;
    const isCurrent = reposLatest.begin();
    reposLoading = true;
    try {
      const result = await repos.list(name, reqPage, PER_PAGE);
      if (!isCurrent()) return;
      orgRepos = result.data;
      totalRepos = result.pagination?.total ?? result.data.length;
      if (reqPage > 1 && result.data.length === 0 && totalRepos > 0) {
        void goto(buildQueryHref(page.url, { page: null }), {
          replaceState: true,
          keepFocus: true,
          noScroll: true,
        });
      }
    } catch (e) {
      if (!isCurrent()) return;
      error = toErrorMessage(e, t('errors.load_failed'));
    } finally {
      if (isCurrent()) {
        reposLoading = false;
      }
    }
  }

  function changePage(nextPage: number) {
    void goto(buildQueryHref(page.url, { page: nextPage === 1 ? null : nextPage }), {
      keepFocus: true,
    });
  }

  async function createTeam() {
    if (!newTeamName.trim() || creatingTeam) return;
    const name = orgName;
    creatingTeam = true;
    error = '';
    try {
      await orgs.createTeam(name, newTeamName.trim(), undefined, newTeamPermission);
      const updated = await orgs.listTeams(name);
      if (name === orgName) {
        newTeamName = '';
        teams = updated;
      }
    } catch (e) {
      if (name === orgName) error = toErrorMessage(e);
    } finally {
      creatingTeam = false;
    }
  }

  async function addOrgMember() {
    const username = newMember.trim();
    if (!username || addingMember) return;
    const name = orgName;
    const role = newMemberRole;
    addingMember = true;
    error = '';
    try {
      const account = await orgs.findUser(username);
      if (name !== orgName) return;
      if (members.some((member) => member.user_id === account.id)) {
        error = t('orgs.member_already_added', { username: account.username });
        return;
      }
      await orgs.addMember(name, account.id, role);
      const updated = await orgs.listMembers(name);
      if (name === orgName) {
        newMember = '';
        members = updated;
      }
    } catch (e) {
      if (name === orgName) error = toErrorMessage(e);
    } finally {
      addingMember = false;
    }
  }

  async function handleRepoCreated(repoName: string, repoOwner: string) {
    showCreateRepo = false;
    await goto(`/${repoOwner}/${repoName}`);
  }
</script>

<svelte:head>
  <title>{org ? (org.display_name || org.name) : page.params.name} · {t('orgs.title')} · IronForge</title>
</svelte:head>

<div class="page-container">
  {#if loading}
    <LoadingState />
  {:else if error && !org}
    <ErrorBanner message={error} />
  {:else if org}
    <div class="org-header">
      <div class="org-avatar">{org.name[0]?.toUpperCase() || '?'}</div>
      <div>
        <h1>{org.display_name || org.name}</h1>
        <p class="org-meta">@{org.name} · {t(`orgs.visibility_${org.visibility}`)} · {t('common.created', { date: formatDate(org.created_at) })}</p>
        {#if org.description}<p class="org-desc">{org.description}</p>{/if}
      </div>
      {#if org.can_edit}
        <a class="btn-secondary" href={`/orgs/${encodeURIComponent(org.name)}/webhooks`}>{t('settings.webhooks.title')}</a>
      {/if}
      {#if org.can_edit || org.can_delete}
        <button type="button" class="btn-secondary org-settings" onclick={() => (showSettings = true)}>
          {t('orgs.settings')}
        </button>
      {/if}
    </div>

    {#if showSettings}
      <OrgSettingsModal
        organization={org}
        onClose={() => (showSettings = false)}
        onUpdated={(updated) => { if (org?.id === updated.id) org = { ...org, ...updated }; }}
        onDeleted={() => void goto('/orgs')}
      />
    {/if}

    {#if editingTeam && org.can_edit}
      {#key editingTeam.id}
        <TeamAccessModal org={org.name} team={editingTeam} {members} onClose={() => { editingTeam = null; }} />
      {/key}
    {/if}

    {#if error}
      <ErrorBanner message={error} />
    {/if}

    <!-- Organization Repositories -->
    <div class="section surface" style="margin-bottom: 1.5rem;">
      <div class="org-repos-header">
        <h2>{t('orgs.repositories', { count: String(totalRepos) })}</h2>
        {#if canCreateRepo}
          <div class="org-repo-actions">
            <button type="button" class="btn-primary" onclick={() => (showCreateRepo = !showCreateRepo)}>
              {t('orgs.create_repo')}
            </button>
            <a class="btn-secondary" href={`/imports?owner=${encodeURIComponent(org.name)}`}>
              {t('orgs.import_repo')}
            </a>
          </div>
        {/if}
      </div>
      {#if showCreateRepo && user && canCreateRepo}
        <CreateRepoForm
          owner={user.username}
          organization={org.name}
          onCreated={handleRepoCreated}
          onCancel={() => (showCreateRepo = false)}
        />
      {/if}
      {#if reposLoading && orgRepos.length === 0}
        <LoadingState />
      {:else if orgRepos.length === 0}
        <EmptyState title={t('orgs.no_repos')} />
      {:else}
        <div class="repo-list">
          {#each orgRepos as repo}
            <a href={`/${org.name}/${repo.name}`} class="repo-item">
              <span class="repo-icon">{repo.is_private ? '🔒' : '📖'}</span>
              <span class="repo-name">{repo.name}</span>
              {#if repo.description}<span class="repo-desc">{repo.description}</span>{/if}
            </a>
          {/each}
        </div>
        <Pagination total={totalRepos} page={currentPage} perPage={PER_PAGE} onPageChange={changePage} />
      {/if}
    </div>

    <div class="grid">
      <!-- Teams -->
      <div class="section surface">
        <h2>{t('orgs.teams', { count: String(teams.length) })}</h2>
        {#if org.can_edit}
          <form class="create-form" onsubmit={(event) => { event.preventDefault(); void createTeam(); }}>
            <input type="text" bind:value={newTeamName} placeholder={t('orgs.new_team')} aria-label={t('orgs.new_team')} disabled={creatingTeam} />
            <select bind:value={newTeamPermission} aria-label={t('orgs.team_permission')} disabled={creatingTeam}>
              <option value="read">{t('orgs.permission.read')}</option>
              <option value="write">{t('orgs.permission.write')}</option>
              <option value="admin">{t('orgs.permission.admin')}</option>
            </select>
            <button type="submit" class="btn-secondary btn-sm" disabled={creatingTeam || !newTeamName.trim()}>{t('orgs.create_team')}</button>
          </form>
        {/if}
        {#if teams.length === 0}
          <EmptyState title={t('orgs.no_teams')} />
        {:else}
          {#each teams as team (team.id)}
            <div class="item">
              <span class="item-name">{team.name}</span>
              <span class="item-actions">
                <span class="badge">{t(`orgs.permission.${team.permission}`)}</span>
                {#if org.can_edit}
                  <button type="button" class="btn-secondary btn-sm" onclick={() => { editingTeam = team; }}
                    aria-label={t('orgs.manage_team_title', { team: team.name })}>{t('orgs.manage_team')}</button>
                {/if}
              </span>
            </div>
          {/each}
        {/if}
      </div>

      <!-- Members -->
      <div class="section surface">
        <h2>{t('orgs.members', { count: String(members.length) })}</h2>
        {#if org.can_edit}
          <form class="create-form" onsubmit={(event) => { event.preventDefault(); void addOrgMember(); }}>
            <input type="text" bind:value={newMember} placeholder={t('orgs.member_username')} aria-label={t('orgs.member_username')} disabled={addingMember} />
            <select bind:value={newMemberRole} aria-label={t('orgs.member_role')} disabled={addingMember}>
              <option value="member">{t('orgs.role.member')}</option>
              <option value="admin">{t('orgs.role.admin')}</option>
            </select>
            <button type="submit" class="btn-secondary btn-sm" disabled={addingMember || !newMember.trim()}>{t('orgs.add_member')}</button>
          </form>
        {/if}
        {#if members.length === 0}
          <EmptyState title={t('orgs.no_members')} />
        {:else}
          {#each members as member (member.user_id)}
            <div class="item">
              <span class="item-name">{member.username ? `@${member.username}` : t('orgs.user_number', { id: member.user_id })}</span>
              <span class="badge">{t(`orgs.role.${member.role}`, member.role)}</span>
            </div>
          {/each}
        {/if}
      </div>
    </div>
  {/if}
</div>

<style>
  .org-header { display: flex; align-items: center; flex-wrap: wrap; gap: 1rem; margin-bottom: 2rem; }
  .org-settings { margin-left: auto; }
  .org-avatar { width: 64px; height: 64px; border-radius: 50%; background: var(--accent); color: white; display: flex; align-items: center; justify-content: center; font-size: 1.5rem; font-weight: 700; }
  h1 { color: var(--text-primary); margin: 0; }
  .org-meta { color: var(--text-secondary); font-size: 0.9rem; margin: 0.3rem 0 0; }
  .org-desc { color: var(--text-primary); margin: 0.5rem 0 0; }
  .grid { display: grid; grid-template-columns: 1fr 1fr; gap: 1.5rem; }
  .section {
    padding: 1.25rem;
  }
  h2 {
    color: var(--text-primary);
    margin: 0 0 1rem;
  }
  .create-form { display: flex; flex-wrap: wrap; gap: 0.5rem; margin-bottom: 1rem; align-items: center; }
  .create-form input, .create-form select {
    flex: 1 1 auto;
    width: auto;
    min-width: 7rem;
  }
  .org-repos-header, .org-repo-actions {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 0.5rem;
  }
  .org-repos-header { justify-content: space-between; margin-bottom: 1rem; }
  .org-repos-header h2 { margin: 0; }
  .item { display: flex; align-items: center; justify-content: space-between; gap: 0.5rem; padding: 0.5rem 0; border-bottom: 1px solid var(--border); }
  .item-actions { display: flex; align-items: center; flex-wrap: wrap; gap: 0.5rem; }
  .item:last-child { border-bottom: none; }
  .item-name { color: var(--text-primary); overflow-wrap: anywhere; }
  .badge { background: var(--bg-primary); color: var(--text-secondary); padding: 0.15rem 0.5rem; border-radius: 12px; font-size: 0.75rem; border: 1px solid var(--border); }
  .repo-list { display: flex; flex-direction: column; gap: 0; }
  .repo-item { display: flex; align-items: center; gap: 0.5rem; padding: 0.5rem 0.75rem; color: var(--text-primary); text-decoration: none; border-bottom: 1px solid var(--border); border-radius: 0; }
  .repo-item:last-child { border-bottom: none; }
  .repo-item:hover { background: var(--bg-hover); }
  .repo-icon { font-size: 1rem; }
  .repo-name { font-weight: 500; }
  .repo-desc { color: var(--text-secondary); font-size: 0.85rem; margin-left: auto; }
  @media (max-width: 900px) { .grid { grid-template-columns: 1fr; } }
</style>
