<script lang="ts">
  import { goto } from '$app/navigation';
  import { page } from '$app/state';
  import { admin, type AdminPackageEntry } from '$lib/api/admin';
  import EmptyState from '$lib/components/EmptyState.svelte';
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import LoadingState from '$lib/components/LoadingState.svelte';
  import Pagination from '$lib/components/Pagination.svelte';
  import { createT, formatDateTime } from '$lib/i18n';
  import { PACKAGE_FORMATS, packageFormatLabel } from '$lib/packageFormats';
  import { isAdmin, isAuthReady } from '$lib/stores/auth.svelte';
  import { toErrorMessage } from '$lib/utils/error';
  import { createLatest } from '$lib/utils/latest';
  import { buildQueryHref, readEnumParam, readPageParam } from '$lib/utils/urlQuery';

  const t = createT();
  const latest = createLatest();
  const perPage = 20;
  const inventoryFormats = [...PACKAGE_FORMATS, 'skill', 'mcp-server'] as const;
  const formats = ['', ...inventoryFormats] as const;
  const filters = $derived({
    q: page.url.searchParams.get('q')?.trim() ?? '',
    format: readEnumParam(page.url, 'format', '', formats),
    page: readPageParam(page.url),
  });

  let entries = $state<AdminPackageEntry[]>([]);
  let total = $state(0);
  let loading = $state(true);
  let error = $state('');

  $effect(() => {
    if (!isAuthReady() || !isAdmin()) return;
    void load(filters);
    return latest.invalidate;
  });

  async function load(query: typeof filters) {
    const isCurrent = latest.begin();
    loading = true;
    error = '';
    try {
      const result = await admin.listPackageInventory({ ...query, per_page: perPage }, { signal: isCurrent.signal });
      if (!isCurrent()) return;
      if (query.page > result.pagination.total_pages) {
        await changePage(result.pagination.total_pages, true);
        return;
      }
      entries = result.data;
      total = result.pagination.total;
    } catch (e) {
      if (isCurrent()) error = toErrorMessage(e, t('errors.load_failed'));
    } finally {
      if (isCurrent()) loading = false;
    }
  }

  function submit(event: SubmitEvent & { currentTarget: HTMLFormElement }) {
    event.preventDefault();
    const data = new FormData(event.currentTarget);
    const q = String(data.get('q') ?? '').trim();
    const format = String(data.get('format') ?? '');
    if (q === filters.q && format === filters.format && filters.page === 1) {
      void load(filters);
      return;
    }
    void goto(buildQueryHref(page.url, { q, format, page: null }), { keepFocus: true });
  }

  function changePage(next: number, replaceState = false) {
    return goto(buildQueryHref(page.url, { page: next <= 1 ? null : next }), { keepFocus: true, replaceState });
  }

  function packageHref(entry: AdminPackageEntry) {
    const root = `/${encodeURIComponent(entry.namespace ?? '')}/${encodeURIComponent(entry.repository)}/packages`;
    if (entry.kind === 'container') return `${root}?format=docker`;
    const search = new URLSearchParams({ version: entry.version });
    return `${root}/${encodeURIComponent(entry.format)}/${encodeURIComponent(entry.name)}?${search}`;
  }
</script>

<svelte:head>
  <title>{t('admin.packages.title')} · {t('admin.title')} · IronForge</title>
</svelte:head>

{#snippet packageName(entry: AdminPackageEntry)}
  {#if entry.namespace}<a href={packageHref(entry)}>{entry.name}</a>
  {:else}{entry.name}{/if}
  {#if entry.is_yanked}<small>{t('admin.packages.yanked')}</small>{/if}
  {#if !entry.registry_enabled}<small>{t('admin.packages.registry_disabled')}</small>{/if}
{/snippet}

{#snippet repositoryName(entry: AdminPackageEntry)}
  {entry.namespace ? `${entry.namespace}/${entry.repository}` : entry.repository}
  {#if entry.is_private}<small>{t('admin.repositories.private')}</small>{/if}
{/snippet}

<h1>{t('admin.packages.title')}</h1>

<form class="filters" role="search" onsubmit={submit}>
  <div class="filter-field search-field">
    <label for="inventory-query">{t('admin.packages.search')}</label>
    <input id="inventory-query" type="search" name="q" maxlength="200" value={filters.q} />
  </div>
  <div class="filter-field">
    <label for="inventory-format">{t('packages.format')}</label>
    <select id="inventory-format" name="format" value={filters.format}>
      <option value="">{t('common.all')}</option>
      {#each inventoryFormats as format (format)}
        <option value={format}>{packageFormatLabel(format)}</option>
      {/each}
    </select>
  </div>
  <button type="submit" class="btn-primary">{t('nav.search')}</button>
  {#if filters.q || filters.format}
    <a href="/admin/packages" class="btn-outline">{t('admin.audit.clear_filters')}</a>
  {/if}
</form>

{#if error}
  <ErrorBanner message={error}>
    <button class="btn-outline btn-sm" type="button" onclick={() => load(filters)}>{t('common.retry')}</button>
  </ErrorBanner>
{:else if loading}
  <LoadingState />
{:else}
  <p class="total" role="status">{t('admin.packages.total', { count: total })}</p>
  {#if !entries.length}
    <EmptyState title={t('admin.packages.empty')} />
  {:else}
    <div class="table-wrap surface">
      <table aria-label={t('admin.packages.title')}>
        <thead>
          <tr>
            <th scope="col">{t('admin.packages.package')}</th>
            <th scope="col">{t('packages.version')}</th>
            <th scope="col">{t('packages.format')}</th>
            <th scope="col">{t('admin.repositories.repository')}</th>
            <th scope="col">{t('admin.packages.published')}</th>
          </tr>
        </thead>
        <tbody>
          {#each entries as entry (`${entry.kind}/${entry.id}`)}
            <tr>
              <th scope="row">{@render packageName(entry)}</th>
              <td><code>{entry.version}</code></td>
              <td>{packageFormatLabel(entry.format)}</td>
              <td>{@render repositoryName(entry)}</td>
              <td><time datetime={entry.published_at}>{formatDateTime(entry.published_at)}</time></td>
            </tr>
          {/each}
        </tbody>
      </table>
    </div>
    <ul class="compact-inventory surface" aria-label={t('admin.packages.title')}>
      {#each entries as entry (`${entry.kind}/${entry.id}`)}
        <li>
          <div class="compact-row">
            <strong>{@render packageName(entry)}</strong>
            <code>{entry.version}</code>
          </div>
          <div class="compact-row">
            <span>{@render repositoryName(entry)}</span>
            <span>{packageFormatLabel(entry.format)}</span>
          </div>
          <time datetime={entry.published_at}>{formatDateTime(entry.published_at)}</time>
        </li>
      {/each}
    </ul>
  {/if}
  <Pagination {total} page={filters.page} {perPage} onPageChange={changePage} />
{/if}

<style>
  .filters { display: flex; align-items: flex-end; flex-wrap: wrap; gap: 10px; margin-bottom: 16px; }
  .filter-field { display: grid; gap: 5px; }
  .search-field { flex: 1; min-width: min(14rem, 100%); max-width: 26rem; }
  .total, small { color: var(--text-secondary); font-size: 13px; }
  small { display: block; }
  .table-wrap { overflow-x: auto; }
  table { width: 100%; border-collapse: collapse; }
  td, th { padding: 10px 12px; text-align: start; overflow-wrap: anywhere; }
  tbody tr { border-top: 1px solid var(--border); }
  .compact-inventory { display: none; margin: 0; padding: 0; list-style: none; }

  @media (max-width: 600px) {
    .table-wrap { display: none; }
    .compact-inventory { display: block; }
    .compact-inventory li { display: grid; gap: 6px; padding: 12px; overflow-wrap: anywhere; }
    .compact-inventory li + li { border-top: 1px solid var(--border); }
    .compact-row { display: grid; grid-template-columns: minmax(0, 1fr) minmax(0, 30%); gap: 8px; }
    .compact-row > :last-child { text-align: end; }
    .compact-inventory time { color: var(--text-secondary); font-size: 13px; }
  }
</style>
