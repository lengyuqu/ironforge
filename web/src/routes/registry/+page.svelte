<script lang="ts">
  import { page } from '$app/state';
  import { goto } from '$app/navigation';
  import { skillRegistry, mcpRegistry, type RegistryEntry } from '$lib/api/registries';
  import EmptyState from '$lib/components/EmptyState.svelte';
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import LoadingState from '$lib/components/LoadingState.svelte';
  import { createT, formatDate } from '$lib/i18n';
  import { toErrorMessage } from '$lib/utils/error';
  import { createLatest } from '$lib/utils/latest';
  import { buildQueryHref } from '$lib/utils/urlQuery';

  const t = createT();
  const latest = createLatest();
  const KINDS = ['skills', 'mcp'] as const;
  type Kind = (typeof KINDS)[number];

  const kind = $derived(readKind(page.url.searchParams.get('kind')));
  const query = $derived(page.url.searchParams.get('q')?.trim() ?? '');
  const cursor = $derived(page.url.searchParams.get('cursor') ?? '');

  let entries = $state<RegistryEntry[]>([]);
  let nextCursor = $state<string | null>(null);
  let loading = $state(true);
  let error = $state('');

  function readKind(value: string | null): Kind {
    return value === 'mcp' ? 'mcp' : 'skills';
  }

  $effect(() => {
    void load(kind, query, cursor);
    return latest.invalidate;
  });

  async function load(kindValue: Kind, text: string, after: string) {
    const current = latest.begin();
    loading = true;
    error = '';
    try {
      const api = kindValue === 'mcp' ? mcpRegistry : skillRegistry;
      const result = await api.discover({
        q: text || undefined,
        limit: 20,
        cursor: after || undefined,
      });
      if (!current()) return;
      entries = result.entries;
      nextCursor = result.next_cursor ?? null;
    } catch (e) {
      if (!current()) return;
      error = toErrorMessage(e, t('registry.load_failed'));
      entries = [];
      nextCursor = null;
    } finally {
      if (current()) loading = false;
    }
  }

  function switchKind(next: Kind) {
    void goto(buildQueryHref(page.url, { kind: next === 'skills' ? null : next, cursor: null }), {
      replaceState: false,
      reset: false,
    });
  }

  function search(event: SubmitEvent & { currentTarget: HTMLFormElement }) {
    event.preventDefault();
    const value = String(new FormData(event.currentTarget).get('q') ?? '').trim();
    void goto(buildQueryHref(page.url, { q: value || null, cursor: null }), { reset: false });
  }

  function goPage(cursorValue: string | null) {
    void goto(buildQueryHref(page.url, { cursor: cursorValue }), { reset: false });
  }
</script>

<svelte:head>
  <title>{t('registry.title')} · IronForge</title>
</svelte:head>

<div class="page-container">
  <header class="page-header">
    <h1>{t('registry.title')}</h1>
    <p class="subtitle">{t('registry.subtitle')}</p>
  </header>

  <div class="toolbar">
    <div class="kind-tabs" role="tablist" aria-label={t('registry.kind_label')}>
      {#each KINDS as value (value)}
        <button
          type="button"
          role="tab"
          aria-selected={kind === value}
          class="kind-tab"
          class:active={kind === value}
          onclick={() => switchKind(value)}
        >
          {value === 'skills' ? t('registry.kind_skills') : t('registry.kind_mcp')}
        </button>
      {/each}
    </div>

    <form class="search-form" onsubmit={search}>
      <input name="q" value={query} placeholder={t('registry.search_placeholder')} aria-label={t('registry.search_placeholder')} />
      <button type="submit" class="btn btn-secondary">{t('common.search')}</button>
    </form>
  </div>

  <p class="hint">{kind === 'skills' ? t('registry.skills_hint') : t('registry.mcp_hint')}</p>

  {#if error}
    <ErrorBanner message={error} />
  {/if}

  {#if loading}
    <LoadingState />
  {:else if entries.length === 0}
    <EmptyState title={t('registry.empty')} description={t('registry.empty_hint')} />
  {:else}
    <ul class="entry-list">
      {#each entries as entry (`${entry.owner}/${entry.repo}/${entry.name}`)}
        <li class="entry surface">
          <div class="entry-head">
            <code class="entry-name">{entry.name}</code>
            <span class="entry-version">v{entry.latest_version}</span>
            {#if entry.ownership}
              <span class="ownership-pill" title={t('registry.unverified_hint')}>{entry.ownership}</span>
            {/if}
          </div>
          <p class="entry-desc">{entry.description || t('common.no_description')}</p>
          <div class="entry-meta">
            <a href={`/${entry.owner}/${entry.repo}`}>{entry.owner}/{entry.repo}</a>
            <span>·</span>
            <span>{t('common.updated', { date: formatDate(entry.updated_at) })}</span>
            {#if entry.publisher}
              <span>·</span>
              <span>{entry.publisher.username}</span>
            {/if}
          </div>
          {#if entry.content_digest || entry.digest}
            <div class="entry-digest"><code>{entry.content_digest ?? entry.digest}</code></div>
          {/if}
        </li>
      {/each}
    </ul>

    <div class="pager">
      <button type="button" class="btn btn-secondary" disabled={!cursor} onclick={() => goPage(null)}>
        {t('common.previous_page')}
      </button>
      <button type="button" class="btn btn-secondary" disabled={!nextCursor} onclick={() => goPage(nextCursor)}>
        {t('common.next_page')}
      </button>
    </div>
  {/if}
</div>

<style>
  .toolbar {
    display: flex;
    flex-wrap: wrap;
    gap: 16px;
    align-items: center;
    justify-content: space-between;
    margin-bottom: 12px;
  }

  .kind-tabs {
    display: inline-flex;
    gap: 4px;
    padding: 3px;
    background: var(--bg-secondary);
    border: 1px solid var(--border);
    border-radius: var(--radius);
  }

  .kind-tab {
    padding: 6px 14px;
    border: none;
    border-radius: calc(var(--radius) - 2px);
    background: transparent;
    color: var(--text-secondary);
    font-size: 13px;
    cursor: pointer;
  }

  .kind-tab.active {
    background: var(--bg-primary);
    color: var(--text-primary);
    font-weight: 600;
  }

  .search-form {
    display: flex;
    gap: 8px;
  }

  .search-form input {
    min-width: 240px;
  }

  .hint {
    margin: 0 0 20px;
    color: var(--text-muted);
    font-size: 13px;
  }

  .entry-list {
    display: flex;
    flex-direction: column;
    gap: 12px;
    margin: 0;
    padding: 0;
    list-style: none;
  }

  .entry {
    padding: 14px 16px;
  }

  .entry-head {
    display: flex;
    align-items: center;
    gap: 10px;
    flex-wrap: wrap;
  }

  .entry-name {
    font-size: 15px;
    font-weight: 600;
  }

  .entry-version {
    color: var(--text-secondary);
    font-size: 13px;
  }

  .ownership-pill {
    padding: 1px 8px;
    border-radius: 999px;
    font-size: 11px;
    background: rgba(210, 153, 34, 0.15);
    color: var(--yellow, #d29922);
  }

  .entry-desc {
    margin: 6px 0;
    color: var(--text-secondary);
  }

  .entry-meta {
    display: flex;
    gap: 6px;
    flex-wrap: wrap;
    font-size: 12px;
    color: var(--text-muted);
  }

  .entry-digest {
    margin-top: 6px;
    font-size: 11px;
    color: var(--text-muted);
    overflow-wrap: anywhere;
  }

  .pager {
    display: flex;
    justify-content: space-between;
    margin-top: 20px;
  }
</style>