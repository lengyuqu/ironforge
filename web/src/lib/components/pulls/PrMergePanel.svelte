<script lang="ts">
  import type { ComponentProps } from 'svelte';
  import type { MergeMethod } from '$lib/types/entities';
  import { getRepoContext } from '$lib/stores/repoContext.svelte';
  import { createT } from '$lib/i18n';
  import PrReadiness from './PrReadiness.svelte';
  import PrMergeBox from './PrMergeBox.svelte';

  let { owner, repo, prNumber, pr, mergeQueue, onChanged }: ComponentProps<typeof PrMergeBox> = $props();
  const t = createT();
  const context = getRepoContext();
  const policy = $derived(context?.repoInfo?.merge_policy);
  // A single selection drives readiness, merge, auto-merge and the queue.
  // A repository refresh must not reset an explicit choice still allowed.
  let canMergeNow = $state(false);
  let selected = $state<MergeMethod | undefined>();
  const methods = $derived((['merge', 'squash', 'rebase'] as const)
    .filter((method) => !policy || policy[`allow_${method}`]));
  const strategy = $derived(selected && methods.includes(selected)
    ? selected : policy?.default_merge_method ?? 'merge');
  function choose(method: MergeMethod) {
    selected = method;
  }
</script>

{#if context && !context.repoInfo}
  {#if context.repoInfoFailed}
    <p role="alert">{t('pulls.readiness.load_failed')}</p>
    <button class="btn-secondary" onclick={() => context.refresh()}>{t('common.retry')}</button>
  {:else}
    <p role="status">{t('common.loading')}</p>
  {/if}
{:else}
  <PrReadiness bind:canMergeNow {owner} {repo} {prNumber} {methods} bind:strategy={() => strategy, choose} {onChanged} />
  <PrMergeBox {canMergeNow} {owner} {repo} {prNumber} {pr} {mergeQueue} {methods} bind:strategy={() => strategy, choose} {onChanged} />
{/if}
