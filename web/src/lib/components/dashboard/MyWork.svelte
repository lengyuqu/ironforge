<script lang="ts">
  import { dashboard, type DashboardWork } from '$lib/api/dashboard';
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import { createT } from '$lib/i18n';
  import { getUnreadCount } from '$lib/stores/unread.svelte';
  import { toErrorMessage } from '$lib/utils/error';
  import { createLatest } from '$lib/utils/latest';

  let { userId }: { userId: number } = $props();
  const t = createT();
  const latest = createLatest();
  const sections = [
    { key: 'assigned_issues', path: 'issues' },
    { key: 'requested_reviews', path: 'pulls' },
    { key: 'failed_runs', path: 'pipelines' },
  ] as const;

  let work = $state<DashboardWork | null>(null);
  let loading = $state(true);
  let error = $state('');
  let unread = $derived(getUnreadCount());

  $effect(() => {
    userId;
    void loadWork();
    return latest.invalidate;
  });

  async function loadWork() {
    const current = latest.begin();
    loading = true;
    error = '';
    try {
      const result = await dashboard.work(current.signal);
      if (current()) work = result;
    } catch (e) {
      if (current()) error = toErrorMessage(e);
    } finally {
      if (current()) loading = false;
    }
  }
</script>

<section class="work surface" aria-label={t('dashboard.work.title')}>
  <header>
    <h2>{t('dashboard.work.title')}</h2>
    <a href="/notifications?unread=1">{t('dashboard.work.unread', { count: unread })}</a>
  </header>
  {#if loading}
    <p role="status">{t('common.loading')}</p>
  {:else if error}
    <ErrorBanner message={error} />
    <button type="button" class="btn-secondary" onclick={loadWork}>{t('common.retry')}</button>
  {:else if work}
    <div class="work-sections">
      {#each sections as section (section.key)}
        {@const items = work[section.key]}
        <div>
          <h3>{t(`dashboard.work.${section.key}`)}</h3>
          {#if items.length}
            <ul>
              {#each items as item (`${item.owner}/${item.repo}:${item.number}`)}
                {@const target = section.path === 'pipelines'
                  ? `pipelines?run=${item.number}&failed=1`
                  : `${section.path}/${item.number}`}
                <li>
                  <a href={`/${item.owner}/${item.repo}/${target}`}>{section.path === 'pipelines' ? item.title.replace(/^refs\/heads\//, '') : item.title}</a>
                  <small>{item.owner}/{item.repo} #{item.number}</small>
                </li>
              {/each}
            </ul>
          {:else}
            <p>{t('dashboard.work.empty')}</p>
          {/if}
        </div>
      {/each}
    </div>
  {/if}
</section>

<style>
  .work { padding: 16px; margin-bottom: 20px; }
  header { display: flex; justify-content: space-between; align-items: baseline; flex-wrap: wrap; gap: 6px 16px; }
  h2 { margin: 0; }
  h3 { margin: 0; font-size: 15px; }
  .work-sections { display: grid; grid-template-columns: repeat(auto-fit, minmax(min(100%, 220px), 1fr)); gap: 20px; margin-top: 14px; }
  ul { list-style: none; margin: 5px 0 0; padding: 0; }
  li { padding: 7px 0; overflow-wrap: anywhere; }
  li + li { border-top: 1px solid var(--border); }
  small { display: block; }
  small, p { color: var(--text-secondary); }
</style>
