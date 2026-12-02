<script lang="ts">
  import { goto } from '$app/navigation';
  import { page } from '$app/state';
  import { repos, type CommitDiff } from '$lib/api/repos';
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import LoadingState from '$lib/components/LoadingState.svelte';
  import PrDiffView from '$lib/components/pulls/PrDiffView.svelte';
  import { createT } from '$lib/i18n';
  import { toErrorMessage } from '$lib/utils/error';
  import { createLatest } from '$lib/utils/latest';
  import { buildCommitHref, buildTreeHref } from '$lib/utils/repoUrls';
  import { buildQueryHref, readPositiveIntParam } from '$lib/utils/urlQuery';

  let { owner, repo, sha, parents }: { owner: string; repo: string; sha: string; parents: string[] } = $props();
  const t = createT();
  const latest = createLatest();
  const requestedParent = $derived(readPositiveIntParam(page.url, 'parent') ?? 1);
  const parent = $derived(requestedParent <= parents.length ? requestedParent : 1);
  const parentSha = $derived(parents[parent - 1]);

  let diff = $state<CommitDiff | null>(null);
  let loading = $state(true);
  let error = $state('');

  $effect(() => {
    void load(owner, repo, sha, parents.length ? parent : undefined);
    return latest.invalidate;
  });

  async function load(owner: string, repo: string, sha: string, parent?: number) {
    const current = latest.begin();
    loading = true;
    error = '';
    diff = null;
    try {
      const result = await repos.commitDiff(owner, repo, sha, parent, current.signal);
      if (current()) diff = result;
    } catch (e) {
      if (current()) error = toErrorMessage(e, t('errors.load_failed'));
    } finally {
      if (current()) loading = false;
    }
  }

  function changeParent(number: number) {
    void goto(buildQueryHref(page.url, { parent: number > 1 ? number : null }), { keepFocus: true, noScroll: true });
  }
</script>

<section aria-labelledby="commit-changes-title" class="changes">
  <div class="changes-header">
    <h2 id="commit-changes-title">{t('commit.diff.title')}</h2>
    <a class="btn-outline btn-sm" href={buildTreeHref(owner, repo, sha, '')}>{t('commit.diff.browse')}</a>
  </div>
  <div class="changes-controls">
    {#if parents.length > 1}
      <label>
        {t('commit.diff.compare_parent')}
        <select value={String(parent)} onchange={(event) => changeParent(Number(event.currentTarget.value))}>
          {#each parents as id, index (index)}
            <option value={String(index + 1)}>{index + 1} · {id.slice(0, 12)}</option>
          {/each}
        </select>
      </label>
    {/if}
    {#if parentSha}
      <a href={buildCommitHref(owner, repo, '', parentSha)}>{t('commit.diff.open_parent', { sha: parentSha.slice(0, 12) })}</a>
    {:else}
      <span class="text-secondary">{t('commit.diff.initial')}</span>
    {/if}
  </div>
  {#if loading}
    <LoadingState />
  {:else if error}
    <ErrorBanner message={error}>
      <button class="btn-outline btn-sm" onclick={() => load(owner, repo, sha, parents.length ? parent : undefined)}>{t('common.retry')}</button>
    </ErrorBanner>
  {:else if diff}
    {#if diff.files_truncated}
      <p class="text-secondary">{t('commit.diff.files_truncated', { count: diff.stats.files_changed })}</p>
    {/if}
    <PrDiffView {owner} {repo} diffData={diff} />
  {/if}
</section>

<style>
  .changes { margin-top: 24px; }
  .changes-header, .changes-controls { display: flex; align-items: center; flex-wrap: wrap; gap: 10px 16px; margin-bottom: 12px; }
  .changes-header { justify-content: space-between; }
  h2 { margin: 0; }
  label { display: flex; align-items: center; flex-wrap: wrap; gap: 8px; }
</style>
