<script lang="ts">
  import { goto } from '$app/navigation';
  import { page } from '$app/state';
  import { repositoryActivity, type RepositoryEvent } from '$lib/api/repositoryActivity';
  import EmptyState from '$lib/components/EmptyState.svelte';
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import LoadingState from '$lib/components/LoadingState.svelte';
  import { createT, formatDateTime } from '$lib/i18n';
  import { toErrorMessage } from '$lib/utils/error';
  import { createLatest } from '$lib/utils/latest';
  import { buildQueryHref, readEnumParam } from '$lib/utils/urlQuery';

  const t = createT();
  const latest = createLatest();
  const PER_PAGE = 25;
  const filters = ['all', 'push', 'issues', 'pulls', 'releases'] as const;
  const eventTypes: Record<(typeof filters)[number], string | undefined> = {
    all: undefined,
    push: 'push',
    issues: 'issues,issue.opened,issue.closed,issue.comment',
    pulls: 'pull_request,pull_request.opened,pull_request.closed,pull_request.merged',
    releases: 'release,release.created,release.deleted',
  };

  const owner = $derived(page.params.owner!);
  const repo = $derived(page.params.repo!);
  const filter = $derived(readEnumParam(page.url, 'type', 'all', filters));
  let events = $state<RepositoryEvent[]>([]);
  let nextCursor = $state<number | null>(null);
  let retentionDays = $state<number | null>(null);
  let loading = $state(true);
  let error = $state('');

  $effect(() => {
    events = [];
    nextCursor = null;
    retentionDays = null;
    void load(owner, repo, filter, 0);
    return latest.invalidate;
  });

  async function load(reqOwner: string, reqRepo: string, reqFilter: typeof filter, since: number) {
    const isCurrent = latest.begin();
    error = '';
    loading = true;
    try {
      const result = await repositoryActivity.list(reqOwner, reqRepo, since, PER_PAGE + 1, eventTypes[reqFilter], {
        signal: isCurrent.signal,
      });
      if (!isCurrent()) return;
      const batch = result.events.slice(0, PER_PAGE);
      events = since === 0 ? batch : [...events, ...batch];
      nextCursor = result.events.length > PER_PAGE ? batch.at(-1)!.id : null;
      retentionDays = result.retention_days;
    } catch (e) {
      if (isCurrent()) error = toErrorMessage(e, t('errors.load_failed'));
    } finally {
      if (isCurrent()) loading = false;
    }
  }

  function subject(event: RepositoryEvent): { text?: string; href?: string } {
    const payload = event.payload;
    const item = payload?.pull_request ?? payload?.issue;
    if (item?.number && Number.isSafeInteger(item.number) && item.number > 0) {
      const section = payload?.pull_request ? 'pulls' : 'issues';
      return { text: `#${item.number}${item.title ? ` ${item.title}` : ''}`, href: `/${owner}/${repo}/${section}/${item.number}` };
    }
    if (payload?.release) return { text: payload.release.title || payload.release.tag_name };
    return { text: payload?.branch ?? payload?.ref };
  }
</script>

<svelte:head>
  <title>{t('repo.activity.title')} · {owner}/{repo} · IronForge</title>
</svelte:head>

<div class="activity-header">
  <div>
    <h1>{t('repo.activity.title')}</h1>
    {#if retentionDays !== null}<p class="muted">{t('repo.activity.retention', { days: retentionDays })}</p>{/if}
  </div>
  <div class="activity-controls">
    <label for="event-type">{t('repo.activity.filter')}</label>
    <select id="event-type" value={filter} onchange={(event) => goto(buildQueryHref(page.url, { type: event.currentTarget.value === 'all' ? null : event.currentTarget.value }), { keepFocus: true })}>
      {#each filters as option}
        <option value={option}>{t(`repo.activity.filters.${option}`)}</option>
      {/each}
    </select>
  </div>
</div>

{#if error}
  <ErrorBanner message={error}>
    <button type="button" class="btn btn-sm" onclick={() => load(owner, repo, filter, nextCursor ?? 0)}>{t('common.retry')}</button>
  </ErrorBanner>
{/if}

{#if loading && !events.length}
  <LoadingState />
{:else if !error && !events.length}
  <EmptyState title={t('repo.activity.empty')} />
{:else if events.length}
  <ol class="gh-card activity-list">
    {#each events as event (event.id)}
      {@const target = subject(event)}
      <li>
        <div class="event-header">
          <strong>{t(`repo.activity.events.${event.type.replaceAll('.', '_')}`, event.type)}</strong>
          <time datetime={event.created_at}>{formatDateTime(event.created_at)}</time>
        </div>
        {#if target.href}<a href={target.href}>{target.text}</a>
        {:else if target.text}<div>{target.text}</div>{/if}
        {#if event.envelope?.actor?.username}<span class="muted">{event.envelope.actor.username}</span>{/if}
      </li>
    {/each}
  </ol>
  {#if nextCursor !== null && !error}
    <button type="button" class="btn-outline" disabled={loading} onclick={() => load(owner, repo, filter, nextCursor!)}>
      {loading ? t('common.loading') : t('repo.activity.more')}
    </button>
  {/if}
{/if}

<style>
  .activity-header, .activity-controls, .event-header { display: flex; align-items: center; flex-wrap: wrap; gap: 8px; }
  .activity-header, .event-header { justify-content: space-between; }
  .activity-header { margin-bottom: 16px; }
  h1, p { margin: 0; }
  .muted, time { color: var(--text-secondary); font-size: 13px; }
  .activity-list { padding: 0; list-style: none; }
  li { padding: 12px 16px; overflow-wrap: anywhere; }
  li + li { border-top: 1px solid var(--border); }
</style>
