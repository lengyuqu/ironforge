<script lang="ts">
  // Repo browser toolbar — branch selector dropdown, "new file" action and
  // path breadcrumb. Pure presentation: navigation intent is delegated via
  // onSelectBranch; breadcrumb/tree links are built from props.
  import Dropdown from '$lib/components/Dropdown.svelte';
  import { buildRepoQuery, buildTreeHref, isBranchBrowseRef } from '$lib/utils/repoUrls';
  import { createT } from '$lib/i18n';
  import type { Branch } from '$lib/types/entities';

  interface Props {
    owner: string;
    repo: string;
    ref: string;
    path: string;
    branches: Branch[];
    tags?: { name: string }[];
    currentRefLabel: string;
    canApplyPatch?: boolean;
    onSelectBranch: (branchName: string) => void;
  }

  let { owner, repo, ref, path, branches, tags = [], currentRefLabel, canApplyPatch = false, onSelectBranch }: Props = $props();

  const t = createT();
  let search = $state('');
  let query = $derived(search.trim().toLowerCase());
  let matchingBranches = $derived(branches.filter((branch) => branch.name.toLowerCase().includes(query)));
  let matchingTags = $derived(tags.filter((tag) => tag.name.toLowerCase().includes(query)));
  let parts = $derived(path ? path.split('/') : []);
  let isTag = $derived(ref.startsWith('refs/tags/'));
  const newFileHref = $derived(
    `/${owner}/${repo}/new${buildRepoQuery(ref || currentRefLabel, path ? `${path}/` : '')}`,
  );

  function selectBranch(branchName: string, close: () => void) {
    onSelectBranch(branchName);
    search = '';
    close();
  }
</script>

<div class="repo-toolbar">
  <div class="branch-selector">
    <Dropdown ariaLabel={t('repo.select_branch')} triggerClass="btn-outline" placement="left" popupRole="dialog">
      {#snippet trigger()}
        🌿 {currentRefLabel} <span aria-hidden="true">▾</span>
      {/snippet}
      {#snippet menu(close)}
        <div class="reference-search">
          <input type="search" bind:value={search} aria-label={t('repo.browser.search_refs')} placeholder={t('repo.browser.search_refs')} />
        </div>
        <div class="reference-options">
          {#if matchingBranches.length}
            <div class="reference-label">{t('repo.browser.branches')}</div>
            {#each matchingBranches as b (b.name)}
              <button type="button" class="dropdown-item" class:active={!isTag && b.name === currentRefLabel}
                onclick={() => selectBranch(`refs/heads/${b.name}`, close)}>
                {b.name} {b.is_default ? t('repo.browser.default_branch') : ''}
              </button>
            {/each}
          {/if}
          {#if matchingTags.length}
            <div class="reference-label">{t('repo.browser.tags')}</div>
            {#each matchingTags as tag (tag.name)}
              <button type="button" class="dropdown-item" class:active={ref === `refs/tags/${tag.name}`}
                onclick={() => selectBranch(`refs/tags/${tag.name}`, close)}>
                {tag.name}
              </button>
            {/each}
          {/if}
          {#if !matchingBranches.length && !matchingTags.length}
            <div class="reference-label">{t('repo.browser.no_matching_refs')}</div>
          {/if}
        </div>
      {/snippet}
    </Dropdown>
  </div>

  <div class="breadcrumb">
    <a href={buildTreeHref(owner, repo, ref, '')}>{repo}</a>
    {#each parts as part, i}
      <span class="sep" aria-hidden="true">/</span>
      {#if i + 1 === parts.length}
        <span aria-current="page">{part}</span>
      {:else}
        <a href={buildTreeHref(owner, repo, ref, parts.slice(0, i + 1).join('/'))}>{part}</a>
      {/if}
    {/each}
  </div>
  <div class="toolbar-actions">
    <a href={`/${owner}/${repo}/search`} class="btn-outline btn-sm">{t('repo.code_search.title')}</a>
    <a href={`/${owner}/${repo}/branches`} class="btn-outline btn-sm">{t('repo.browser.branches')}</a>
    <a href={`/${owner}/${repo}/tags`} class="btn-outline btn-sm">{t('repo.browser.tags')}</a>
    {#if canApplyPatch && branches.length}
      <a href={`/${encodeURIComponent(owner)}/${encodeURIComponent(repo)}/apply-patch`} class="btn-outline btn-sm">{t('repo.patch.title')}</a>
    {/if}
    {#if isBranchBrowseRef(ref)}
      <a href={newFileHref} class="btn-outline btn-sm">➕ {t('repo.new_file')}</a>
    {/if}
  </div>
</div>

<style>
  .repo-toolbar {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 16px;
    margin-bottom: 16px;
  }
  .toolbar-actions {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
    margin-inline-start: auto;
  }

  .breadcrumb {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 4px;
    font-size: 14px;
  }
  .breadcrumb a { color: var(--accent); font-weight: 600; }
  .sep { color: var(--text-muted); }
  .reference-search { padding: 8px; }
  .reference-search input { width: min(16rem, 72vw); }
  .reference-options { max-height: 18rem; overflow: auto; }
  .reference-label { padding: 6px 16px; color: var(--text-muted); font-size: 12px; }
</style>
