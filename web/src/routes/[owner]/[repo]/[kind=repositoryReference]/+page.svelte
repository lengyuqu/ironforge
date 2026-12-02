<script lang="ts">
  import { page } from '$app/state';
  import { ApiError, withApiBase } from '$lib/api/_base.svelte';
  import { hasBranchDeletionRoute, repos } from '$lib/api/repos';
  import { confirmDialog } from '$lib/components/confirm.svelte';
  import EmptyState from '$lib/components/EmptyState.svelte';
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import Icon from '$lib/components/Icon.svelte';
  import LoadingState from '$lib/components/LoadingState.svelte';
  import ReferenceForm from '$lib/components/repo/ReferenceForm.svelte';
  import { createT } from '$lib/i18n';
  import { getRepoContext } from '$lib/stores/repoContext.svelte';
  import { isLoggedIn } from '$lib/stores/auth.svelte';
  import type { Branch } from '$lib/types/entities';
  import { toErrorMessage } from '$lib/utils/error';
  import { createLatest } from '$lib/utils/latest';
  import { buildArchiveApiPath, buildBranchComparisonHref, buildHistoryHref, buildTreeHref, isCommitRef } from '$lib/utils/repoUrls';

  const t = createT();
  const latest = createLatest();
  const deletion = createLatest();
  const repoContext = getRepoContext();
  const archives = [{ format: 'zip', label: 'ZIP' }, { format: 'tar.gz', label: 'TAR.GZ' }] as const;

  const owner = $derived(page.params.owner!);
  const repo = $derived(page.params.repo!);
  const showTags = $derived(page.params.kind === 'tags');
  const title = $derived(t(showTags ? 'repo.browser.tags' : 'repo.browser.branches'));

  let refs = $state<Branch[]>([]);
  let search = $state('');
  let loading = $state(true);
  let error = $state('');
  let actionError = $state('');
  let deleting = $state<string | null>(null);
  let manager = $state<{ previous?: string } | null>(null);
  const defaultBranch = $derived(repoContext?.repoInfo?.default_branch || refs.find((ref) => ref.is_default)?.name);
  const canWrite = $derived(isLoggedIn() && Boolean(repoContext?.repoInfo?.viewer_can_write));
  const canDeleteBranch = $derived(!showTags && canWrite && Boolean(defaultBranch));

  function isDefault(ref: Branch): boolean {
    return !showTags && (defaultBranch ? ref.name === defaultBranch : Boolean(ref.is_default));
  }

  const filteredRefs = $derived.by(() => {
    const query = search.trim().toLowerCase();
    return refs.filter((ref) => ref.name.toLowerCase().includes(query)).sort((a, b) =>
      Number(isDefault(b)) - Number(isDefault(a)) || a.name.localeCompare(b.name, undefined, { numeric: true })
    );
  });

  $effect(() => {
    search = '';
    actionError = '';
    deleting = null;
    manager = null;
    void loadRefs();
    return () => {
      latest.invalidate();
      deletion.invalidate();
    };
  });

  async function loadRefs() {
    const fetchRefs = showTags ? repos.tags : repos.branches;
    const isCurrent = latest.begin();
    loading = true;
    error = '';
    try {
      const result = await fetchRefs(owner, repo, { signal: isCurrent.signal });
      if (isCurrent()) refs = result;
    } catch (e) {
      if (isCurrent()) error = toErrorMessage(e, t('errors.load_failed'));
    } finally {
      if (isCurrent()) loading = false;
    }
  }

  async function removeReference(name: string) {
    if (!canWrite || deleting) return;
    if (!showTags && (!canDeleteBranch || name === defaultBranch || !hasBranchDeletionRoute(name))) return;
    const scope = { owner, repo, tag: showTags };
    const active = deletion.begin();
    deleting = name;
    actionError = '';
    try {
      const preview = scope.tag
        ? await repos.previewTagDeletion(scope.owner, scope.repo, name, active.signal)
        : await repos.previewBranchDeletion(scope.owner, scope.repo, name, active.signal)
          .then((result) => ({ dry_run: result.dry_run, name: result.would_delete?.branch, sha: result.would_delete?.sha }));
      if (!active()) return;
      const sha = preview.sha;
      if (preview.dry_run !== true || preview.name !== name || !sha || !isCommitRef(sha)) {
        throw new Error(t(scope.tag ? 'repo.refs.invalid_change_preview' : 'repo.refs.invalid_delete_preview'));
      }
      const confirmed = await confirmDialog({
        title: t(scope.tag ? 'repo.refs.delete_tag' : 'repo.refs.delete_branch'),
        message: scope.tag
          ? t('repo.refs.delete_tag_confirm', { tag: name, sha: sha.slice(0, 12) })
          : t('repo.refs.delete_branch_confirm', { branch: name, sha: sha.slice(0, 12) }),
        variant: 'danger',
      });
      if (!confirmed || !active() || !canWrite || (!scope.tag && name === defaultBranch)) return;
      if (scope.tag) await repos.deleteTag(scope.owner, scope.repo, name, sha);
      else await repos.deleteBranch(scope.owner, scope.repo, name, sha);
      if (active()) await loadRefs();
    } catch (e) {
      if (active()) actionError = e instanceof ApiError && e.reason === 'REF_ADVANCED'
        ? t(scope.tag ? 'repo.refs.reference_moved' : 'repo.refs.branch_moved') : toErrorMessage(e);
    } finally {
      if (active()) deleting = null;
    }
  }
</script>

<svelte:head>
  <title>{title} · {owner}/{repo} · IronForge</title>
</svelte:head>

<section aria-labelledby="ref-title">
  <div class="ref-header">
    <h1 id="ref-title">{title}</h1>
    <div class="ref-actions">
      <input type="search" bind:value={search} placeholder={t('repo.browser.search_refs')}
        aria-label={t('repo.browser.search_refs')} />
      {#if canWrite}
        <button type="button" class="btn-primary" disabled={deleting !== null} onclick={() => { manager = {}; }}>
          {t(showTags ? 'repo.refs.create_tag' : 'repo.refs.create_branch')}
        </button>
      {/if}
    </div>
  </div>

  <nav class="ref-tabs" aria-label={t('repo.refs.navigation')}>
    <a class="btn-outline btn-sm" href={`/${owner}/${repo}/branches`} aria-current={showTags ? undefined : 'page'}>
      {t('repo.browser.branches')}
    </a>
    <a class="btn-outline btn-sm" href={`/${owner}/${repo}/tags`} aria-current={showTags ? 'page' : undefined}>
      {t('repo.browser.tags')}
    </a>
  </nav>

  {#if actionError}<ErrorBanner message={actionError} />{/if}

  {#if error}
    <ErrorBanner message={error}>
      <button type="button" class="btn btn-sm" onclick={loadRefs}>{t('common.retry')}</button>
    </ErrorBanner>
  {:else if loading}
    <LoadingState />
  {:else if !filteredRefs.length}
    <EmptyState title={t(refs.length ? 'repo.browser.no_matching_refs' : showTags ? 'repo.refs.no_tags' : 'repo.refs.no_branches')} />
  {:else}
    <ul class="gh-card refs-list">
      {#each filteredRefs as ref (ref.name)}
        {@const gitRef = `refs/${showTags ? 'tags' : 'heads'}/${ref.name}`}
        <li>
          <div class="ref-name">
            <Icon name={showTags ? 'tag' : 'git-fork'} size={16} />
            <a href={buildTreeHref(owner, repo, gitRef, '')}>{ref.name}</a>
            {#if isDefault(ref)}<span class="default-label">{t('repo.browser.default_branch')}</span>{/if}
          </div>
          <div class="ref-actions">
            <a href={buildHistoryHref(owner, repo, gitRef, '')} class="btn-outline btn-sm">
              {t('repo.tabs.commits')}
            </a>
            {#if showTags}
              {#each archives as { format, label } (format)}
                <a href={withApiBase(buildArchiveApiPath(owner, repo, gitRef, format))}
                  class="btn-outline btn-sm" download aria-label={t('repo.refs.archive', { format: label, ref: ref.name })}>
                  {label}
                </a>
              {/each}
              {#if canWrite}
                <button class="btn-outline btn-sm" type="button" disabled={deleting !== null}
                  aria-label={t('repo.refs.delete_tag_named', { tag: ref.name })} onclick={() => removeReference(ref.name)}>
                  {deleting === ref.name ? t('common.loading') : t('common.delete')}
                </button>
              {/if}
            {:else if !isDefault(ref)}
              <a href={buildBranchComparisonHref(owner, repo, defaultBranch, ref.name)}
                class="btn-outline btn-sm" aria-label={t('pulls.compare.compare_named', { branch: ref.name })}>
                {t('pulls.compare.short_action')}
              </a>
              {#if canWrite}
                <button class="btn-outline btn-sm" type="button" disabled={deleting !== null}
                  aria-label={t('repo.refs.rename_branch_named', { branch: ref.name })} onclick={() => { manager = { previous: ref.name }; }}>
                  {t('repo.refs.rename')}
                </button>
              {/if}
              {#if canDeleteBranch && hasBranchDeletionRoute(ref.name)}
                <button class="btn-outline btn-sm" type="button" disabled={deleting !== null}
                  aria-label={t('repo.refs.delete_branch_named', { branch: ref.name })} onclick={() => removeReference(ref.name)}>
                  {deleting === ref.name ? t('common.loading') : t('common.delete')}
                </button>
              {/if}
            {/if}
          </div>
        </li>
      {/each}
    </ul>
  {/if}
</section>

{#if manager && canWrite}
  <ReferenceForm {owner} {repo} kind={showTags ? 'tag' : 'branch'} previous={manager.previous} {defaultBranch}
    onClose={() => { manager = null; }} onSaved={() => {
      manager = null;
      search = '';
      void loadRefs();
    }} />
{/if}

<style>
  .ref-header, .ref-tabs, .ref-name, .ref-actions, li {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 8px;
  }
  .ref-header, li { justify-content: space-between; }
  h1 { margin: 0; }
  input { width: min(20rem, 100%); }
  .ref-tabs { margin: 12px 0 16px; }
  .ref-tabs a[aria-current='page'] { color: var(--accent); border-color: var(--accent); }
  .refs-list { padding: 0; list-style: none; }
  li { padding: 12px 16px; }
  li + li { border-top: 1px solid var(--border); }
  .ref-name { min-width: 0; }
  .ref-name a { overflow-wrap: anywhere; font-family: var(--font-mono); }
  .default-label { color: var(--text-muted); font-size: 12px; }
</style>
