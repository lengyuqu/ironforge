<script lang="ts">
  import { page } from '$app/state';
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import EmptyState from '$lib/components/EmptyState.svelte';
  import LoadingState from '$lib/components/LoadingState.svelte';
  import {
    aiRepo,
    type AiIndexReport,
    type AiRepoMap,
    type AiRepoSummary,
    type AiIssueSummary,
    type AiPrSummary,
    type AiTreeResponse,
    type AiSymbolItem,
  } from '$lib/api/aiRepo';
  import { createT } from '$lib/i18n';
  import { toErrorMessage } from '$lib/utils/error';
  import { createLatest } from '$lib/utils/latest';

  const t = createT();
  const latest = createLatest();

  const owner = $derived(page.params.owner!);
  const repo = $derived(page.params.repo!);

  let map = $state<AiRepoMap | null>(null);
  let mapLoading = $state(true);
  let mapError = $state('');
  let budget = $state('4000');

  let indexReport = $state<AiIndexReport | null>(null);
  let indexing = $state(false);
  let indexError = $state('');

  let symbolQuery = $state('');
  let symbols = $state<AiSymbolItem[] | null>(null);
  let symbolsLoading = $state(false);
  let symbolsError = $state('');
  let symbolsPartial = $state(false);

  let summary = $state<AiRepoSummary | null>(null);
  let summaryError = $state('');
  let tree = $state<AiTreeResponse | null>(null);
  let treeLoading = $state(true);
  let treeError = $state('');
  let treePath = $state('');
  let issueList = $state<AiIssueSummary[]>([]);
  let prList = $state<AiPrSummary[]>([]);
  let listError = $state('');

  $effect(() => {
    void loadMap(owner, repo);
    void loadSummary(owner, repo);
    // The tree is loaded from the root here; `openTreePath` drives it after
    // that. Reading `treePath` inside the effect would make every drill-down
    // re-run the whole block (a second tree request for the same directory).
    void loadTree(owner, repo, '');
    void loadLists(owner, repo);
    return latest.invalidate;
  });

  async function loadLists(reqOwner: string, reqRepo: string) {
    try {
      listError = '';
      const [issues, prs] = await Promise.all([
        aiRepo.issues(reqOwner, reqRepo, { limit: 20 }),
        aiRepo.prs(reqOwner, reqRepo, { limit: 20 }),
      ]);
      issueList = issues;
      prList = prs;
    } catch (e) {
      listError = toErrorMessage(e, t('ai_repo.lists_failed'));
      issueList = [];
      prList = [];
    }
  }

  async function loadSummary(reqOwner: string, reqRepo: string) {
    try {
      summaryError = '';
      summary = await aiRepo.summary(reqOwner, reqRepo);
    } catch (e) {
      summaryError = toErrorMessage(e, t('ai_repo.summary_failed'));
      summary = null;
    }
  }

  async function loadTree(reqOwner: string, reqRepo: string, path: string) {
    try {
      treeLoading = true;
      treeError = '';
      tree = await aiRepo.tree(reqOwner, reqRepo, { path: path || undefined, limit: 200 });
    } catch (e) {
      treeError = toErrorMessage(e, t('ai_repo.tree_failed'));
      tree = null;
    } finally {
      treeLoading = false;
    }
  }

  /** Open a directory in the tree, or climb back to the repository root. */
  function openTreePath(path: string) {
    treePath = path;
    void loadTree(owner, repo, path);
  }

  async function loadMap(reqOwner: string, reqRepo: string) {
    const isCurrent = latest.begin();
    mapLoading = true;
    mapError = '';
    try {
      const result = await aiRepo.map(reqOwner, reqRepo, { budget });
      if (isCurrent()) map = result;
    } catch (e) {
      if (isCurrent()) {
        mapError = toErrorMessage(e, t('ai_repo.map_failed'));
        map = null;
      }
    } finally {
      if (isCurrent()) mapLoading = false;
    }
  }

  async function rebuildIndex() {
    try {
      indexing = true;
      indexError = '';
      indexReport = await aiRepo.index(owner, repo);
      await loadMap(owner, repo);
    } catch (e) {
      indexError = toErrorMessage(e, t('ai_repo.index_failed'));
    } finally {
      indexing = false;
    }
  }

  async function searchSymbols(event: SubmitEvent) {
    event.preventDefault();
    const name = symbolQuery.trim();
    if (!name) {
      symbols = null;
      return;
    }
    try {
      symbolsLoading = true;
      symbolsError = '';
      const result = await aiRepo.symbols(owner, repo, { name, limit: 50 });
      symbols = result.items;
      symbolsPartial = result.partial;
    } catch (e) {
      symbolsError = toErrorMessage(e, t('ai_repo.symbols_failed'));
      symbols = null;
    } finally {
      symbolsLoading = false;
    }
  }
</script>

<svelte:head>
  <title>{t('ai_repo.title')} · {owner}/{repo} · IronForge</title>
</svelte:head>

<div class="ai-page">
  <header class="page-header">
    <h1>{t('ai_repo.title')}</h1>
    <p class="subtitle">{t('ai_repo.subtitle')}</p>
  </header>

  <section class="settings-section">
    <h2>{t('ai_repo.summary_title')}</h2>
    {#if summaryError}
      <ErrorBanner message={summaryError} />
    {:else if summary}
      <p class="entry-meta">
        <code>{summary.full_name}</code> · {t('ai_repo.summary_branch', { branch: summary.default_branch })}
        · {t('ai_repo.summary_counts', { stars: summary.stars_count, forks: summary.forks_count })}
      </p>
      {#if summary.description}<p class="entry-desc">{summary.description}</p>{/if}
    {/if}
  </section>

  <section class="settings-section">
    <h2>{t('ai_repo.tree_title')}</h2>
    {#if treeError}
      <ErrorBanner message={treeError} />
    {/if}
    {#if treePath}
      <button type="button" class="link-button" onclick={() => openTreePath('')}>
        ← {t('ai_repo.tree_root')}
      </button>
    {/if}
    {#if treeLoading}
      <LoadingState compact />
    {:else if tree && tree.entries.length > 0}
      <ul class="tree-list">
        {#each tree.entries as entry (entry.path)}
          <li>
            {#if entry.type === 'tree'}
              <button type="button" class="link-button" onclick={() => openTreePath(entry.path)}>
                {entry.path}/
              </button>
            {:else}
              <code>{entry.path}</code>
            {/if}
            <span class="meta">{entry.type}{#if entry.size != null} · {entry.size} B{/if}</span>
          </li>
        {/each}
      </ul>
      {#if tree.truncated}<p class="field-hint">{t('ai_repo.tree_truncated')}</p>{/if}
    {:else}
      <p class="field-hint">{t('ai_repo.tree_empty')}</p>
    {/if}
  </section>

  <section class="settings-section">
    <h2>{t('ai_repo.lists_title')}</h2>
    {#if listError}<ErrorBanner message={listError} />{/if}
    <div class="lists">
      <div>
        <h3>{t('ai_repo.lists_issues')}</h3>
        {#if issueList.length === 0}
          <p class="field-hint">{t('ai_repo.lists_empty')}</p>
        {:else}
          <ul class="item-list">
            {#each issueList as issue (issue.number)}
              <li>
                <a href={`/${owner}/${repo}/issues/${issue.number}`}>#{issue.number}</a>
                <span>{issue.title}</span>
              </li>
            {/each}
          </ul>
        {/if}
      </div>
      <div>
        <h3>{t('ai_repo.lists_prs')}</h3>
        {#if prList.length === 0}
          <p class="field-hint">{t('ai_repo.lists_empty')}</p>
        {:else}
          <ul class="item-list">
            {#each prList as pr (pr.number)}
              <li>
                <a href={`/${owner}/${repo}/pulls/${pr.number}`}>#{pr.number}</a>
                <span>{pr.title}</span>
              </li>
            {/each}
          </ul>
        {/if}
      </div>
    </div>
  </section>

  <section class="settings-section">
    <h2>{t('ai_repo.index_title')}</h2>
    <p class="field-hint">{t('ai_repo.index_hint')}</p>
    {#if indexError}<ErrorBanner message={indexError} />{/if}
    {#if indexReport}
      <div class="report surface">
        <strong>{t('ai_repo.index_done')}</strong>
        <ul>
          <li>{t('ai_repo.index_files', { count: indexReport.indexed_files })}</li>
          <li>{t('ai_repo.index_definitions', { count: indexReport.definitions_written })}</li>
          <li>{t('ai_repo.index_commit', { sha: indexReport.commit_sha.slice(0, 10) })}</li>
        </ul>
      </div>
    {/if}
    <button type="button" class="btn btn-primary" disabled={indexing} onclick={rebuildIndex}>
      {indexing ? t('ai_repo.indexing') : t('ai_repo.reindex')}
    </button>
  </section>

  <section class="settings-section">
    <h2>{t('ai_repo.map_title')}</h2>
    <div class="map-toolbar">
      <label>
        {t('ai_repo.budget_label')}
        <input bind:value={budget} inputmode="numeric" onchange={() => loadMap(owner, repo)} />
      </label>
      {#if map}
        <span class="meta">
          {t('ai_repo.map_meta', { tokens: map.estimated_tokens, files: map.files.length })}
        </span>
      {/if}
    </div>

    {#if mapError}
      <ErrorBanner message={mapError} />
    {/if}

    {#if mapLoading}
      <LoadingState />
    {:else if !map || map.files.length === 0}
      <EmptyState title={t('ai_repo.map_empty')} description={t('ai_repo.map_empty_hint')} />
    {:else}
      <ul class="map-list">
        {#each map.files as file (file.path)}
          <li class="map-file surface">
            <div class="map-file-head">
              <code>{file.path}</code>
              <span class="meta">{file.language}</span>
            </div>
            <ul class="item-list">
              {#each file.items as item (item.name + item.start_line)}
                <li>
                  <span class="kind">{item.kind}</span>
                  <code>{item.name}</code>
                  <span class="lines">{item.start_line}–{item.end_line}</span>
                </li>
              {/each}
            </ul>
            {#if file.notice}<p class="meta">{file.notice}</p>{/if}
          </li>
        {/each}
      </ul>
    {/if}
  </section>

  <section class="settings-section">
    <h2>{t('ai_repo.symbols_title')}</h2>
    <form class="symbol-form" onsubmit={searchSymbols}>
      <input bind:value={symbolQuery} placeholder={t('ai_repo.symbols_placeholder')} aria-label={t('ai_repo.symbols_title')} />
      <button type="submit" class="btn btn-secondary" disabled={symbolsLoading}>
        {t('common.search')}
      </button>
    </form>
    {#if symbolsError}<ErrorBanner message={symbolsError} />{/if}
    {#if symbolsPartial}<p class="field-hint">{t('ai_repo.symbols_partial')}</p>{/if}
    {#if symbols}
      {#if symbols.length === 0}
        <EmptyState title={t('ai_repo.symbols_empty')} />
      {:else}
        <ul class="item-list">
          {#each symbols as symbol (`${symbol.path}:${symbol.start_line}:${symbol.name}`)}
            <li>
              <span class="kind">{symbol.kind}</span>
              <code>{symbol.name}</code>
              <span class="lines">{symbol.path}:{symbol.start_line}</span>
              {#if symbol.confidence !== 'exact'}<span class="meta">{symbol.confidence}</span>{/if}
            </li>
          {/each}
        </ul>
      {/if}
    {/if}
  </section>
</div>

<style>
  .ai-page {
    max-width: 980px;
  }

  .page-header h1 {
    margin: 0 0 6px;
  }

  .page-header .subtitle {
    margin: 0 0 20px;
    color: var(--text-secondary);
  }

  h2 {
    margin: 0 0 8px;
    font-size: 16px;
  }

  .report {
    padding: 12px 14px;
    margin: 12px 0;
  }

  .report ul {
    margin: 8px 0 0;
    padding-left: 18px;
    color: var(--text-secondary);
    font-size: 13px;
  }

  .map-toolbar {
    display: flex;
    align-items: end;
    gap: 16px;
    margin-bottom: 12px;
  }

  .map-toolbar label {
    display: flex;
    flex-direction: column;
    gap: 4px;
    font-size: 12px;
    color: var(--text-secondary);
  }

  .map-toolbar input {
    width: 120px;
  }

  .map-list {
    display: flex;
    flex-direction: column;
    gap: 10px;
    margin: 0;
    padding: 0;
    list-style: none;
  }

  .map-file {
    padding: 12px 14px;
  }

  .map-file-head {
    display: flex;
    gap: 10px;
    align-items: baseline;
    flex-wrap: wrap;
  }

  .item-list {
    display: flex;
    flex-direction: column;
    gap: 4px;
    margin: 8px 0 0;
    padding: 0;
    list-style: none;
    font-size: 13px;
  }

  .item-list li {
    display: flex;
    gap: 8px;
    align-items: baseline;
    flex-wrap: wrap;
  }

  .kind {
    padding: 0 6px;
    border-radius: 4px;
    background: var(--bg-primary);
    border: 1px solid var(--border);
    font-size: 11px;
    color: var(--text-secondary);
  }

  .lines,
  .meta {
    color: var(--text-muted);
    font-size: 12px;
  }

  .symbol-form {
    display: flex;
    gap: 8px;
    margin-bottom: 12px;
  }

  .tree-list {
    display: flex;
    flex-direction: column;
    gap: 3px;
    margin: 8px 0 0;
    padding: 0;
    list-style: none;
    max-height: 320px;
    overflow: auto;
    font-size: 13px;
  }

  .tree-list li {
    display: flex;
    justify-content: space-between;
    gap: 12px;
  }

  .link-button {
    padding: 0;
    border: none;
    background: none;
    color: var(--accent);
    font: inherit;
    cursor: pointer;
  }

  .entry-desc {
    margin: 6px 0;
    color: var(--text-secondary);
  }

  .lists {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(280px, 1fr));
    gap: 20px;
  }

  .lists h3 {
    margin: 0 0 6px;
    font-size: 13px;
    color: var(--text-secondary);
    text-transform: uppercase;
  }
</style>
