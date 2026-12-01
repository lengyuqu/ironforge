<script lang="ts">
  import { toErrorMessage } from '$lib/utils/error';
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import LoadingState from '$lib/components/LoadingState.svelte';
  import EmptyState from '$lib/components/EmptyState.svelte';
  import { page } from '$app/state';
  import { goto } from '$app/navigation';
  import { wiki } from '$lib/api/client.svelte';
  import type { WikiPageSummary } from '$lib/types/entities';
  import { createT, formatDate } from '$lib/i18n';
  import { createLatest } from '$lib/utils/latest';

  const t = createT();
  const latest = createLatest();

  let owner = $derived(page.params.owner!);
  let repo = $derived(page.params.repo!);
  let pageList = $state<WikiPageSummary[]>([]);
  let loading = $state(true);
  let error = $state('');
  let showCreate = $state(false);
  let newTitle = $state('');
  let newContent = $state('');
  let pageSearch = $state('');
  let home = $derived(pageList.find((wikiPage) => wikiPage.title.toLowerCase() === 'home'));
  let matchingPages = $derived(pageList.filter((wikiPage) =>
    wikiPage.title.toLowerCase().includes(pageSearch.trim().toLowerCase())
  ));

  $effect(() => { void loadPages(); });

  async function loadPages() {
    const reqOwner = owner;
    const reqRepo = repo;
    const isCurrent = latest.begin();
    try {
      loading = true;
      error = '';
      const list = await wiki.list(reqOwner, reqRepo);
      if (!isCurrent()) return;
      pageList = list;
    } catch (e) {
      if (!isCurrent()) return;
      error = toErrorMessage(e, t('common.unknown_error'));
    } finally {
      if (isCurrent()) {
        loading = false;
      }
    }
  }

  async function handleCreate(e: Event) {
    e.preventDefault();
    try {
      const createdTitle = newTitle;
      await wiki.create(owner, repo, createdTitle, newContent);
      showCreate = false;
      newTitle = '';
      newContent = '';
      await goto(`/${owner}/${repo}/wiki/${encodeURIComponent(createdTitle)}`);
    } catch (e) {
      error = toErrorMessage(e, t('common.unknown_error'));
    }
  }
</script>

<svelte:head>
  <title>{t('repo.tabs.wiki')} · {owner}/{repo} · IronForge</title>
</svelte:head>

<div class="toolbar">
  <h2>{t('wiki.pages')}</h2>
  <div class="wiki-actions">
    {#if home}
      <a class="btn-secondary" href={`/${owner}/${repo}/wiki/${encodeURIComponent(home.title)}`}>
        {t('wiki.home')}
      </a>
    {/if}
    <button class="btn-primary" onclick={() => showCreate = !showCreate}>{t('wiki.new')}</button>
  </div>
</div>

{#if showCreate}
  <div class="create-form surface">
    <form onsubmit={handleCreate}>
      <label>
        {t('wiki.create_form.title')}
        <input type="text" bind:value={newTitle} required placeholder={t('wiki.create_form.title_placeholder')} />
      </label>
      <label>
        {t('wiki.create_form.content')}
        <textarea bind:value={newContent} rows="8" required placeholder={t('wiki.create_form.content_placeholder')}></textarea>
      </label>
      <div class="form-actions">
        <button type="submit" class="btn-primary">{t('wiki.create_form.submit')}</button>
        <button type="button" class="btn-secondary" onclick={() => showCreate = false}>{t('wiki.create_form.cancel')}</button>
      </div>
    </form>
  </div>
{/if}

{#if error}
  <ErrorBanner message={error} />
{/if}

{#if loading}
  <LoadingState />
{:else if pageList.length === 0}
  <EmptyState title={t('wiki.empty')} />
{:else}
  <input class="wiki-search" type="search" bind:value={pageSearch}
    aria-label={t('wiki.search_pages')} placeholder={t('wiki.search_pages')} />
  {#if matchingPages.length}
  <div class="page-list">
    {#each matchingPages as p (p.id)}
      <a href={`/${owner}/${repo}/wiki/${encodeURIComponent(p.title)}`} class="wiki-item">
        📄 {p.title}
        <span class="text-secondary text-sm">{formatDate(p.updated_at)}</span>
      </a>
    {/each}
  </div>
  {:else}
    <EmptyState title={t('wiki.no_matching_pages')} />
  {/if}
{/if}

<style>
  .toolbar { display: flex; align-items: center; justify-content: space-between; gap: 8px; flex-wrap: wrap; margin-bottom: 16px; }
  .wiki-actions { display: flex; align-items: center; gap: 8px; }
  .wiki-search { display: block; width: min(100%, 22rem); margin-bottom: 12px; }

  .create-form {
    padding: 24px;
    margin-bottom: 24px;
  }
  form { display: flex; flex-direction: column; gap: 14px; }
  label { display: flex; flex-direction: column; gap: 6px; font-size: 13px; font-weight: 600; }
  textarea {
    resize: vertical;
  }

  .page-list { border: 1px solid var(--border); border-radius: var(--radius); overflow: hidden; }
  .wiki-item {
    display: flex; align-items: center; justify-content: space-between;
    padding: 12px 16px; border-bottom: 1px solid var(--border-light);
    text-decoration: none; color: var(--text-primary); font-size: 14px;
  }
  .wiki-item:last-child { border-bottom: none; }
  .wiki-item:hover { background: var(--bg-secondary); text-decoration: none; }
</style>
