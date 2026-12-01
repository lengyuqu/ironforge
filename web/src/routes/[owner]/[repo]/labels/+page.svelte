<script lang="ts">
  import { goto } from '$app/navigation';
  import { page } from '$app/state';
  import { labels } from '$lib/api/labels';
  import EmptyState from '$lib/components/EmptyState.svelte';
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import LoadingState from '$lib/components/LoadingState.svelte';
  import LabelGrid from '$lib/components/labels/LabelGrid.svelte';
  import { createT } from '$lib/i18n';
  import { isLoggedIn } from '$lib/stores/auth.svelte';
  import { getRepoContext } from '$lib/stores/repoContext.svelte';
  import type { Label } from '$lib/types/entities';
  import { toErrorMessage } from '$lib/utils/error';
  import { createLatest } from '$lib/utils/latest';
  import { buildQueryHref, readEnumParam } from '$lib/utils/urlQuery';

  const t = createT();
  const latest = createLatest();
  const repoContext = getRepoContext();
  const sorts = ['name', 'most_open'] as const;
  const owner = $derived(page.params.owner!);
  const repo = $derived(page.params.repo!);
  const repoHref = $derived(`/${encodeURIComponent(owner)}/${encodeURIComponent(repo)}`);
  const query = $derived(page.url.searchParams.get('q')?.trim() ?? '');
  const order = $derived(readEnumParam(page.url, 'sort', 'name', sorts));
  let entries = $state<Label[]>([]);
  let loading = $state(true);
  let error = $state('');

  const filtered = $derived.by(() => {
    const q = query.toLowerCase();
    const matching = entries.filter((label) => label.name.toLowerCase().includes(q) || label.description?.toLowerCase().includes(q));
    if (order === 'most_open') matching.sort((a, b) => (b.open_issues ?? 0) - (a.open_issues ?? 0));
    return matching;
  });

  $effect(() => {
    void load(owner, repo);
    return latest.invalidate;
  });

  async function load(owner: string, repo: string) {
    const current = latest.begin();
    loading = true;
    error = '';
    try {
      const result = await labels.list(owner, repo, { include_counts: true, signal: current.signal });
      if (current()) entries = result;
    } catch (e) {
      if (current()) error = toErrorMessage(e, t('errors.load_failed'));
    } finally {
      if (current()) loading = false;
    }
  }

  function search(event: SubmitEvent & { currentTarget: HTMLFormElement }) {
    event.preventDefault();
    const fields = new FormData(event.currentTarget);
    const q = String(fields.get('q') ?? '').trim();
    const sort = fields.get('sort') === 'most_open' ? 'most_open' : null;
    void goto(buildQueryHref(page.url, { q, sort }), { keepFocus: true });
  }

  function issueHref(id: number, state: 'open' | 'closed' | 'all') {
    const filters = new URLSearchParams({ label_id: String(id) });
    if (state !== 'open') filters.set('state', state);
    return `${repoHref}/issues?${filters}`;
  }
</script>

<svelte:head>
  <title>{t('labels.directory.title')} · {owner}/{repo} · IronForge</title>
</svelte:head>

<section aria-labelledby="repo-labels-title">
  <a href={`${repoHref}/issues`}>{t('issues.title')}</a>
  <div class="labels-header">
    <h1 id="repo-labels-title">{t('labels.directory.title')}</h1>
    {#if isLoggedIn() && repoContext?.repoInfo?.viewer_can_write}
      <a href={`${repoHref}/settings/labels`} class="btn-outline">{t('labels.directory.manage')}</a>
    {/if}
  </div>

  <form class="label-search" role="search" onsubmit={search}>
    <label class="label-query">
      {t('labels.directory.search')}
      <input type="search" name="q" value={query} maxlength="200" />
    </label>
    <label>
      {t('labels.directory.sort_by')}
      <select name="sort" value={order}>
        <option value="name">{t('labels.directory.sort_name')}</option>
        <option value="most_open">{t('labels.directory.sort_most_open')}</option>
      </select>
    </label>
    <button class="btn-primary" type="submit">{t('nav.search')}</button>
    {#if query}<a class="btn-outline" href={buildQueryHref(page.url, { q: null })}>{t('labels.directory.clear')}</a>{/if}
  </form>

  {#if loading}
    <LoadingState />
  {:else if error}
    <ErrorBanner message={error}>
      <button class="btn-outline btn-sm" type="button" onclick={() => load(owner, repo)}>{t('common.retry')}</button>
    </ErrorBanner>
  {:else if filtered.length}
    <LabelGrid items={filtered} {issueHref} />
  {:else}
    <EmptyState title={query ? t('labels.directory.no_results') : t('settings.no_labels')} />
  {/if}
</section>

<style>
  .labels-header, .label-search { display: flex; flex-wrap: wrap; align-items: end; gap: 8px 12px; margin-bottom: 16px; }
  .labels-header { align-items: center; justify-content: space-between; margin-top: 8px; }
  h1 { margin: 0; }
  .label-search label { display: grid; gap: 6px; min-width: 0; }
  .label-query { flex: 1 1 14rem; max-width: 28rem; }
  .label-search input, .label-search select { min-width: 0; width: 100%; }
</style>
