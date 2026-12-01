<script lang="ts">
  import type { BranchComparison } from '$lib/api/pulls';
  import { createT } from '$lib/i18n';
  import { buildCommitHref } from '$lib/utils/repoUrls';
  import PrDiffView from './PrDiffView.svelte';

  let { owner, repo, comparison }: { owner: string; repo: string; comparison: BranchComparison } = $props();
  const t = createT();
</script>

<section class="comparison" aria-label={t('pulls.compare.action')}>
  {#if comparison.existing_open_pull_requests.length}
    <div role="status">
      {t('pulls.compare.existing')}
      {#each comparison.existing_open_pull_requests as number (number)}
        <a href={`/${owner}/${repo}/pulls/${number}`}>#{number}</a>
      {/each}
    </div>
  {/if}
  {#if comparison.commits.length}
    <h3>{t('pulls.compare.commits', { count: comparison.commits.length })}</h3>
    {#if comparison.commits_truncated}<p class="muted">{t('pulls.compare.truncated')}</p>{/if}
    <ul>
      {#each comparison.commits as commit (commit.sha)}
        <li>
          <a href={buildCommitHref(owner, repo, comparison.diff.head_branch, commit.sha)}>
            <code>{commit.sha.slice(0, 7)}</code>
          </a> {commit.title}
        </li>
      {/each}
    </ul>
  {:else}
    <p role="status">{t('pulls.compare.no_commits')}</p>
  {/if}
  <PrDiffView {owner} {repo} diffData={comparison.diff} />
</section>

<style>
  .comparison {
    padding: 12px;
    border: 1px solid var(--border);
    border-radius: 6px;
    overflow-wrap: anywhere;
    min-width: 0;
  }
  .comparison ul { padding-inline-start: 22px; max-height: 16rem; overflow: auto; }
  .muted { color: var(--text-muted); }
</style>
