<script lang="ts">
  import { page } from '$app/state';
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import EmptyState from '$lib/components/EmptyState.svelte';
  import LoadingState from '$lib/components/LoadingState.svelte';
  import {
    aiRepo,
    type AiIndexReport,
    type AiRepoMap,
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

  $effect(() => {
    void loadMap(owner, repo);
    return latest.invalidate;
  });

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
</style>