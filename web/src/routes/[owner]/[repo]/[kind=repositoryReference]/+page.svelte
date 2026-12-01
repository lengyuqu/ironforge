<script lang="ts">
  import { page } from '$app/state';
  import { withApiBase } from '$lib/api/_base.svelte';
  import { repos } from '$lib/api/client.svelte';
  import EmptyState from '$lib/components/EmptyState.svelte';
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import Icon from '$lib/components/Icon.svelte';
  import LoadingState from '$lib/components/LoadingState.svelte';
  import { createT } from '$lib/i18n';
  import { getRepoContext } from '$lib/stores/repoContext.svelte';
  import type { Branch } from '$lib/types/entities';
  import { toErrorMessage } from '$lib/utils/error';
  import { createLatest } from '$lib/utils/latest';
  import { buildArchiveApiPath, buildBranchComparisonHref, buildHistoryHref, buildTreeHref } from '$lib/utils/repoUrls';

  const t = createT();
  const latest = createLatest();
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
  const defaultBranch = $derived(repoContext?.repoInfo?.default_branch || refs.find((ref) => ref.is_default)?.name);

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
    void loadRefs();
    return () => latest.invalidate();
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
</script>

<svelte:head>
  <title>{title} · {owner}/{repo} · IronForge</title>
</svelte:head>

<section aria-labelledby="ref-title">
  <div class="ref-header">
    <h1 id="ref-title">{title}</h1>
    <input type="search" bind:value={search} placeholder={t('repo.browser.search_refs')}
      aria-label={t('repo.browser.search_refs')} />
  </div>

  <nav class="ref-tabs" aria-label={t('repo.refs.navigation')}>
    <a class="btn-outline btn-sm" href={`/${owner}/${repo}/branches`} aria-current={showTags ? undefined : 'page'}>
      {t('repo.browser.branches')}
    </a>
    <a class="btn-outline btn-sm" href={`/${owner}/${repo}/tags`} aria-current={showTags ? 'page' : undefined}>
      {t('repo.browser.tags')}
    </a>
  </nav>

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
            {:else if !isDefault(ref)}
              <a href={buildBranchComparisonHref(owner, repo, defaultBranch, ref.name)}
                class="btn-outline btn-sm" aria-label={t('pulls.compare.compare_named', { branch: ref.name })}>
                {t('pulls.compare.short_action')}
              </a>
            {/if}
          </div>
        </li>
      {/each}
    </ul>
  {/if}
</section>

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
