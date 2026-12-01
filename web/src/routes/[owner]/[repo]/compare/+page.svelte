<script lang="ts">
  import { goto } from '$app/navigation';
  import { page } from '$app/state';
  import { pulls, repos } from '$lib/api/client.svelte';
  import type { BranchComparison } from '$lib/api/pulls';
  import EmptyState from '$lib/components/EmptyState.svelte';
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import LoadingState from '$lib/components/LoadingState.svelte';
  import BranchComparisonView from '$lib/components/pulls/BranchComparisonView.svelte';
  import { createT } from '$lib/i18n';
  import { isAuthReady, isLoggedIn } from '$lib/stores/auth.svelte';
  import { getRepoContext } from '$lib/stores/repoContext.svelte';
  import { toErrorMessage } from '$lib/utils/error';
  import { createLatest } from '$lib/utils/latest';
  import { buildBranchComparisonHref, buildCommitHref } from '$lib/utils/repoUrls';

  const t = createT();
  const repoContext = getRepoContext();
  const branchesLatest = createLatest();
  const comparisonLatest = createLatest();
  const owner = $derived(page.params.owner!);
  const repo = $derived(page.params.repo!);
  const root = $derived(`/${encodeURIComponent(owner)}/${encodeURIComponent(repo)}`);

  let branches = $state<{ name: string; is_default: boolean }[]>([]);
  let branchesLoading = $state(false);
  let branchError = $state('');
  let comparison = $state<BranchComparison | null>(null);
  let comparing = $state(false);
  let compareError = $state('');
  let formError = $state('');

  const defaultBranch = $derived(branches.find((branch) => branch.name === repoContext?.repoInfo?.default_branch)?.name
    ?? branches.find((branch) => branch.is_default)?.name ?? branches[0]?.name ?? '');
  const base = $derived(page.url.searchParams.get('base') || defaultBranch);
  const head = $derived(page.url.searchParams.get('head') ?? '');
  const request = $derived({ owner, repo, base, head });
  const signInHref = $derived(`/login?${new URLSearchParams({ redirect: buildBranchComparisonHref(owner, repo, base, head) })}`);

  $effect(() => {
    if (!isAuthReady() || !isLoggedIn()) return;
    void loadBranches(owner, repo);
    return branchesLatest.invalidate;
  });

  $effect(() => {
    if (!isAuthReady() || !isLoggedIn()) return;
    void loadComparison(request);
    return comparisonLatest.invalidate;
  });

  async function loadBranches(owner: string, repo: string) {
    const current = branchesLatest.begin();
    branches = [];
    branchesLoading = true;
    branchError = '';
    try {
      const list = await repos.branches(owner, repo, { signal: current.signal });
      if (current()) branches = list;
    } catch (e) {
      if (current()) branchError = toErrorMessage(e, t('errors.load_failed'));
    } finally {
      if (current()) branchesLoading = false;
    }
  }

  async function loadComparison({ owner, repo, base, head }: typeof request) {
    const current = comparisonLatest.begin();
    comparison = null;
    compareError = '';
    formError = '';
    comparing = Boolean(base && head && base !== head);
    if (!base || !head || base === head) return;
    try {
      const result = await pulls.compare(owner, repo, base, head, current.signal);
      if (current()) comparison = result;
    } catch (e) {
      if (current()) compareError = toErrorMessage(e, t('errors.load_failed'));
    } finally {
      if (current()) comparing = false;
    }
  }

  function compare(event: SubmitEvent & { currentTarget: HTMLFormElement }) {
    event.preventDefault();
    const formData = new FormData(event.currentTarget);
    const nextBase = String(formData.get('base') ?? '');
    const nextHead = String(formData.get('head') ?? '');
    formError = '';
    if (nextBase === nextHead) {
      formError = t('pulls.create_form.same_branch');
      return;
    }
    const href = buildBranchComparisonHref(owner, repo, nextBase, nextHead);
    if (href === page.url.pathname + page.url.search) {
      void loadComparison(request);
    } else {
      void goto(href, { keepFocus: true });
    }
  }
</script>

<svelte:head>
  <title>{t('pulls.compare.action')} · {owner}/{repo} · IronForge</title>
</svelte:head>

<div class="comparison-header">
  <h1>{t('pulls.compare.action')}</h1>
  <a href={`${root}/branches`}>{t('repo.browser.branches')}</a>
</div>

{#if !isAuthReady()}
  <LoadingState />
{:else if !isLoggedIn()}
  <EmptyState title={t('pulls.compare.sign_in_required')}>
    <a href={signInHref} class="btn-primary">{t('nav.sign_in')}</a>
  </EmptyState>
{:else}
  <form class="compare-form gh-card" onsubmit={compare}>
    <div>
      <label for="comparison-head">{t('pulls.create_form.from')}</label>
      <select name="head" id="comparison-head" value={head} required disabled={branchesLoading}>
        <option value="" disabled>{t('pulls.create_form.select_branch')}</option>
        {#if head && !branches.some((branch) => branch.name === head)}<option value={head}>{head}</option>{/if}
        {#each branches as branch (branch.name)}
          <option value={branch.name}>{branch.name}</option>
        {/each}
      </select>
    </div>
    <div>
      <label for="comparison-base">{t('pulls.create_form.into')}</label>
      <select name="base" id="comparison-base" value={base} required disabled={branchesLoading}>
        <option value="" disabled>{t('pulls.create_form.select_branch')}</option>
        {#if base && !branches.some((branch) => branch.name === base)}<option value={base}>{base}</option>{/if}
        {#each branches as branch (branch.name)}
          <option value={branch.name}>{branch.name}</option>
        {/each}
      </select>
    </div>
    <button type="submit" class="btn-primary" disabled={branchesLoading || comparing}>{t('pulls.compare.short_action')}</button>
  </form>
  {#if branchError}
    <ErrorBanner message={branchError}>
      <button type="button" class="btn-outline btn-sm" onclick={() => loadBranches(owner, repo)}>{t('common.retry')}</button>
    </ErrorBanner>
  {/if}
  {#if formError}<ErrorBanner message={formError} />{/if}

  {#if comparing || (branchesLoading && !comparison && !compareError)}
    <LoadingState />
  {:else if compareError}
    <ErrorBanner message={compareError}>
      <button type="button" class="btn-outline btn-sm" onclick={() => loadComparison(request)}>{t('common.retry')}</button>
    </ErrorBanner>
  {:else if comparison}
    <div class="comparison-context">
      <span>
        {t('pulls.create_form.into')}
        <a href={buildCommitHref(owner, repo, comparison.diff.base_branch, comparison.base_sha)}>
          <code>{comparison.base_sha.slice(0, 7)}</code>
        </a>
      </span>
      <span>
        {t('pulls.create_form.from')}
        <a href={buildCommitHref(owner, repo, comparison.diff.head_branch, comparison.head_sha)}>
          <code>{comparison.head_sha.slice(0, 7)}</code>
        </a>
      </span>
      {#if comparison.commits.length && !comparison.existing_open_pull_requests.length}
        <a class="btn-secondary" href={`${root}/pulls?${new URLSearchParams({
          new: '1', base: comparison.diff.base_branch, head: comparison.diff.head_branch,
        })}`}>{t('pulls.new')}</a>
      {/if}
    </div>
    <BranchComparisonView {owner} {repo} {comparison} />
  {:else if !formError}
    <EmptyState title={t('pulls.compare.pick_branches')} />
  {/if}
{/if}

<style>
  .comparison-header, .comparison-context, .compare-form { display: flex; flex-wrap: wrap; align-items: center; gap: 8px 16px; }
  .comparison-header { justify-content: space-between; margin-bottom: 16px; }
  h1 { margin: 0; }
  .compare-form { align-items: flex-end; padding: 12px; margin-bottom: 16px; }
  .compare-form div { display: grid; flex: 1 1 12rem; gap: 6px; min-width: 0; }
  select { width: 100%; min-width: 0; }
  .comparison-context { margin-bottom: 12px; }
  .comparison-context a.btn-secondary { margin-inline-start: auto; }
</style>
