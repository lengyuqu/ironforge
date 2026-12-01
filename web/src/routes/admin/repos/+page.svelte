<script lang="ts">
  import { goto } from '$app/navigation';
  import { page } from '$app/state';
  import { admin, type AdminRepository } from '$lib/api/admin';
  import EmptyState from '$lib/components/EmptyState.svelte';
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import LoadingState from '$lib/components/LoadingState.svelte';
  import Pagination from '$lib/components/Pagination.svelte';
  import { createT, formatDateTime } from '$lib/i18n';
  import { isAdmin, isAuthReady } from '$lib/stores/auth.svelte';
  import { toErrorMessage } from '$lib/utils/error';
  import { createLatest } from '$lib/utils/latest';
  import { buildQueryHref, readEnumParam, readPageParam } from '$lib/utils/urlQuery';

  const t = createT();
  const latest = createLatest();
  const PER_PAGE = 20;
  const VISIBILITIES = ['all', 'public', 'private'] as const;
  const search = $derived(page.url.searchParams.get('q')?.trim() ?? '');
  const visibility = $derived(readEnumParam(page.url, 'visibility', 'all', VISIBILITIES));
  const currentPage = $derived(readPageParam(page.url));
  let draftQuery = $derived(search);
  let draftVisibility = $derived(visibility);
  let repositories = $state<AdminRepository[]>([]);
  let total = $state(0);
  let loading = $state(true);
  let error = $state('');

  $effect(() => {
    if (!isAuthReady() || !isAdmin()) return;
    void load(search, visibility, currentPage);
    return latest.invalidate;
  });

  async function load(q: string, filter: typeof visibility, requestedPage: number) {
    const isCurrent = latest.begin();
    loading = true;
    error = '';
    try {
      const result = await admin.listRepositories({
        q,
        visibility: filter === 'all' ? undefined : filter,
        page: requestedPage,
        per_page: PER_PAGE,
      }, { signal: isCurrent.signal });
      if (!isCurrent()) return;
      repositories = result.data;
      total = result.pagination.total;
      if (requestedPage > result.pagination.total_pages) {
        void changePage(result.pagination.total_pages, true);
      }
    } catch (e) {
      if (isCurrent()) error = toErrorMessage(e, t('errors.load_failed'));
    } finally {
      if (isCurrent()) loading = false;
    }
  }

  function submit(event: SubmitEvent) {
    event.preventDefault();
    const q = draftQuery.trim();
    if (q === search && draftVisibility === visibility && currentPage === 1) {
      void load(q, draftVisibility, 1);
      return;
    }
    void goto(buildQueryHref(page.url, { q, visibility: draftVisibility === 'all' ? null : draftVisibility, page: null }), { keepFocus: true });
  }

  function changePage(next: number, replaceState = false) {
    return goto(buildQueryHref(page.url, { page: next > 1 ? next : null }), { keepFocus: true, replaceState });
  }
</script>

<svelte:head>
  <title>{t('admin.repositories.title')} · {t('admin.title')} · IronForge</title>
</svelte:head>

<h1>{t('admin.repositories.title')}</h1>
<form class="filters" role="search" onsubmit={submit}>
  <label class="search-field" for="repo-query">
    {t('admin.repositories.search')}
    <input id="repo-query" type="search" maxlength="200" bind:value={draftQuery}>
  </label>
  <label for="repo-visibility">
    {t('admin.repositories.visibility')}
    <select id="repo-visibility" bind:value={draftVisibility}>
      <option value="all">{t('common.all')}</option>
      <option value="public">{t('admin.repositories.public')}</option>
      <option value="private">{t('admin.repositories.private')}</option>
    </select>
  </label>
  <button type="submit" class="btn-primary">{t('nav.search')}</button>
  {#if search || visibility !== 'all'}
    <a href="/admin/repos" class="btn-outline">{t('admin.audit.clear_filters')}</a>
  {/if}
</form>

{#if error}
  <ErrorBanner message={error}>
    <button class="btn btn-sm" type="button" onclick={() => load(search, visibility, currentPage)}>{t('common.retry')}</button>
  </ErrorBanner>
{:else if loading}
  <LoadingState />
{:else}
  <p class="total" role="status">{t('admin.repositories.total', { count: total })}</p>
  {#if !repositories.length}
    <EmptyState title={t('admin.repositories.empty')} />
  {:else}
    <div class="table-wrap surface">
      <table aria-label={t('admin.repositories.title')}>
        <thead>
          <tr>
            <th scope="col">{t('admin.repositories.repository')}</th>
            <th scope="col">{t('admin.repositories.visibility')}</th>
            <th scope="col">{t('admin.repositories.default_branch')}</th>
            <th scope="col">{t('admin.repositories.updated')}</th>
          </tr>
        </thead>
        <tbody>
          {#each repositories as repo (repo.id)}
            <tr>
              <th scope="row">
                {#if repo.namespace}
                  <a href={`/${encodeURIComponent(repo.namespace)}/${encodeURIComponent(repo.name)}`}>{repo.namespace}/{repo.name}</a>
                {:else}
                  {repo.name}
                  <span class="meta">{t('admin.repositories.unknown_namespace', { id: repo.org_id ?? repo.owner_id })}</span>
                {/if}
                <span class="meta">{repo.org_id === null ? t('admin.repositories.personal') : t('admin.repositories.organization')}</span>
              </th>
              <td>{repo.is_private ? t('admin.repositories.private') : t('admin.repositories.public')}</td>
              <td><code>{repo.default_branch}</code></td>
              <td><time datetime={repo.updated_at}>{formatDateTime(repo.updated_at)}</time></td>
            </tr>
          {/each}
        </tbody>
      </table>
    </div>
  {/if}
  <Pagination {total} page={currentPage} perPage={PER_PAGE} onPageChange={changePage} />
{/if}

<style>
  .filters { display: flex; align-items: flex-end; flex-wrap: wrap; gap: 10px; margin-bottom: 16px; }
  label { display: grid; gap: 5px; }
  .search-field { flex: 1; min-width: min(14rem, 100%); max-width: 26rem; }
  .total, .meta { color: var(--text-secondary); font-size: 13px; }
  .meta { display: block; }
  .table-wrap { overflow-x: auto; }
  table { width: 100%; border-collapse: collapse; }
  th, td { padding: 10px 12px; text-align: start; }
  tbody tr { border-top: 1px solid var(--border); }
  tbody th { overflow-wrap: anywhere; }
</style>
