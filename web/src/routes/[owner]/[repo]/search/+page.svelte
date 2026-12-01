<script lang="ts">
  import { goto } from '$app/navigation';
  import { page } from '$app/state';
  import { search, type CodeSearchResult } from '$lib/api/search';
  import EmptyState from '$lib/components/EmptyState.svelte';
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import LoadingState from '$lib/components/LoadingState.svelte';
  import { createT } from '$lib/i18n';
  import { getRepoContext } from '$lib/stores/repoContext.svelte';
  import { toErrorMessage } from '$lib/utils/error';
  import { createLatest } from '$lib/utils/latest';
  import { buildBlobHref } from '$lib/utils/repoUrls';
  import { buildQueryHref, readPageParam } from '$lib/utils/urlQuery';

  const t = createT();
  const latest = createLatest();
  const repoContext = getRepoContext();
  const PER_PAGE = 20;

  const owner = $derived(page.params.owner!);
  const repo = $derived(page.params.repo!);
  const defaultBranch = $derived(repoContext?.repoInfo?.default_branch);
  const appliedQuery = $derived(page.url.searchParams.get('q')?.trim() ?? '');
  const requestedPage = $derived(readPageParam(page.url));
  const currentPage = $derived(Number.isSafeInteger(requestedPage * PER_PAGE) ? requestedPage : 1);
  let query = $derived(appliedQuery);
  let results = $state<CodeSearchResult[]>([]);
  let hasNext = $state(false);
  let loading = $state(false);
  let error = $state('');

  $effect(() => {
    void load(owner, repo, appliedQuery, currentPage);
    return latest.invalidate;
  });

  async function load(reqOwner: string, reqRepo: string, reqQuery: string, reqPage: number) {
    results = [];
    hasNext = false;
    error = '';
    loading = Boolean(reqQuery);
    if (!reqQuery) return;

    const isCurrent = latest.begin();
    try {
      const matches = await search.code(reqOwner, reqRepo, reqQuery, PER_PAGE + 1, (reqPage - 1) * PER_PAGE, {
        signal: isCurrent.signal,
      });
      if (!isCurrent()) return;
      results = matches.slice(0, PER_PAGE);
      hasNext = matches.length > PER_PAGE;
    } catch (e) {
      if (isCurrent()) error = toErrorMessage(e, t('errors.load_failed'));
    } finally {
      if (isCurrent()) loading = false;
    }
  }

  function submit(event: SubmitEvent) {
    event.preventDefault();
    const nextQuery = query.trim();
    if (nextQuery === appliedQuery && currentPage === 1) {
      if (!loading) void load(owner, repo, nextQuery, 1);
    } else {
      void goto(buildQueryHref(page.url, { q: nextQuery, page: null }), { keepFocus: true });
    }
  }
</script>

<svelte:head>
  <title>{t('repo.code_search.title')} · {owner}/{repo} · IronForge</title>
</svelte:head>

<h1>{t('repo.code_search.title')}</h1>
<form class="search-form" role="search" onsubmit={submit}>
  <input type="search" bind:value={query} aria-label={t('repo.code_search.query')}
    placeholder={t('repo.code_search.query')} aria-describedby="search-branch" />
  <button type="submit" class="btn-primary" disabled={!query.trim()}>{t('nav.search')}</button>
</form>
<p id="search-branch" class="scope">
  {defaultBranch ? t('repo.code_search.branch', { branch: defaultBranch }) : t('repo.code_search.default_branch')}
</p>

{#if error}
  <ErrorBanner message={error}>
    <button type="button" class="btn btn-sm" onclick={() => load(owner, repo, appliedQuery, currentPage)}>{t('common.retry')}</button>
  </ErrorBanner>
{:else if loading}
  <LoadingState />
{:else if appliedQuery}
  {#if results.length === 0}
    <EmptyState title={t('repo.code_search.empty')} />
  {:else}
    <ul class="code-results">
      {#each results as result (result.file_path)}
        <li class="gh-card">
          <div class="result-header">
            <a href={buildBlobHref(owner, repo, defaultBranch ? `refs/heads/${defaultBranch}` : '', result.file_path)}>{result.file_path}</a>
            {#if result.language}<span>{result.language}</span>{/if}
          </div>
          {#if result.snippet}
            <pre><code>{#each result.snippet.split(/(<b>[\s\S]*?<\/b>)/g) as part}{#if part.startsWith('<b>') && part.endsWith('</b>')}<mark>{part.slice(3, -4)}</mark>{:else}{part}{/if}{/each}</code></pre>
          {/if}
        </li>
      {/each}
    </ul>
  {/if}

  {#if currentPage > 1 || hasNext}
    <nav class="result-pages" aria-label={t('repo.code_search.pagination')}>
      {#if currentPage > 1}
        <a class="btn-outline btn-sm" rel="prev" href={buildQueryHref(page.url, { page: currentPage === 2 ? null : currentPage - 1 })}>{t('common.previous')}</a>
      {/if}
      <span aria-current="page">{t('repo.history.page', { number: currentPage })}</span>
      {#if hasNext}
        <a class="btn-outline btn-sm" rel="next" href={buildQueryHref(page.url, { page: currentPage + 1 })}>{t('common.next')}</a>
      {/if}
    </nav>
  {/if}
{/if}

<style>
  .search-form, .result-header, .result-pages { display: flex; align-items: center; gap: 8px; }
  .search-form { max-width: 44rem; }
  .search-form input { min-width: 0; flex: 1; }
  .scope, .result-header span { color: var(--text-secondary); font-size: 13px; }
  .code-results { padding: 0; list-style: none; display: grid; gap: 10px; }
  li { min-width: 0; }
  .result-header { justify-content: space-between; flex-wrap: wrap; padding: 12px 16px; }
  .result-header a { overflow-wrap: anywhere; font-family: var(--font-mono); }
  pre { margin: 0; padding: 12px 16px; overflow-x: auto; border-top: 1px solid var(--border); }
  mark { color: inherit; background: var(--accent-subtle); }
  .result-pages { justify-content: flex-end; }
</style>
