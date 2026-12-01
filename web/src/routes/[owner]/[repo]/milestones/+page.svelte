<script lang="ts">
  import { page } from '$app/state';
  import { milestones, type Milestone } from '$lib/api/milestones';
  import EmptyState from '$lib/components/EmptyState.svelte';
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import LoadingState from '$lib/components/LoadingState.svelte';
  import MilestoneGrid from '$lib/components/milestones/MilestoneGrid.svelte';
  import { createT } from '$lib/i18n';
  import { toErrorMessage } from '$lib/utils/error';
  import { createLatest } from '$lib/utils/latest';
  import { buildQueryHref, readEnumParam } from '$lib/utils/urlQuery';

  const t = createT();
  const latest = createLatest();
  const STATES = ['open', 'closed', 'all'] as const;

  const owner = $derived(page.params.owner!);
  const repo = $derived(page.params.repo!);
  const filter = $derived(readEnumParam(page.url, 'state', 'open', STATES));
  let items = $state<Milestone[]>([]);
  let loading = $state(true);
  let error = $state('');
  const open = $derived(items.filter((milestone) => milestone.state === 'open'));
  const closed = $derived(items.filter((milestone) => milestone.state === 'closed'));
  const filtered = $derived(filter === 'all' ? items : filter === 'closed' ? closed : open);

  $effect(() => {
    void load(owner, repo);
    return latest.invalidate;
  });

  async function load(reqOwner: string, reqRepo: string) {
    const isCurrent = latest.begin();
    items = [];
    loading = true;
    error = '';
    try {
      const result = await milestones.list(reqOwner, reqRepo, undefined, { signal: isCurrent.signal });
      if (isCurrent()) items = result;
    } catch (e) {
      if (isCurrent()) error = toErrorMessage(e, t('errors.load_failed'));
    } finally {
      if (isCurrent()) loading = false;
    }
  }

  function issueHref(id: number, state: typeof filter) {
    const params = new URLSearchParams({ milestone: String(id) });
    if (state !== 'open') params.set('state', state);
    return `/${owner}/${repo}/issues?${params}`;
  }
</script>

<svelte:head>
  <title>{t('settings.milestones')} · {owner}/{repo} · IronForge</title>
</svelte:head>

<a href={`/${owner}/${repo}/issues`}>{t('issues.milestones.back')}</a>
<h1>{t('settings.milestones')}</h1>

{#if error}
  <ErrorBanner message={error}>
    <button type="button" class="btn btn-sm" onclick={() => load(owner, repo)}>{t('common.retry')}</button>
  </ErrorBanner>
{:else if loading}
  <LoadingState />
{:else}
  <nav class="filters" aria-label={t('issues.milestones.filters')}>
    <a href={buildQueryHref(page.url, { state: null })}
      class="btn-outline btn-sm" aria-current={filter === 'open' ? 'page' : undefined}>
      {t('issues.milestones.open', 'Open')} ({open.length})
    </a>
    <a href={buildQueryHref(page.url, { state: 'closed' })}
      class="btn-outline btn-sm" aria-current={filter === 'closed' ? 'page' : undefined}>
      {t('issues.milestones.closed', 'Closed')} ({closed.length})
    </a>
    <a href={buildQueryHref(page.url, { state: 'all' })}
      class="btn-outline btn-sm" aria-current={filter === 'all' ? 'page' : undefined}>
      {t('common.all')} ({items.length})
    </a>
  </nav>
  {#if filtered.length}
    <MilestoneGrid items={filtered} {issueHref} />
  {:else}
    <EmptyState title={t('settings.no_milestones')} />
  {/if}
{/if}

<style>
  h1 { margin: 8px 0 16px; }
  .filters { display: flex; flex-wrap: wrap; gap: 8px; margin-bottom: 16px; }
  .filters a[aria-current='page'] { color: var(--accent); border-color: var(--accent); }
</style>
