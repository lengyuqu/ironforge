<script lang="ts">
  import { packages } from '$lib/api/client.svelte';
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import LoadingState from '$lib/components/LoadingState.svelte';
  import { toast } from '$lib/components/toast.svelte';
  import { createT } from '$lib/i18n';
  import { createLatest } from '$lib/utils/latest';
  import { toErrorMessage } from '$lib/utils/error';

  let { owner, repo, host, query = '' }: { owner: string; repo: string; host: string; query?: string } = $props();
  const t = createT();
  const latest = createLatest();
  let image = $state('');
  let tags = $state<string[]>([]);
  let loading = $state(true);
  let error = $state('');
  let visibleTags = $derived(tags.filter((tag) => `${image}:${tag}`.toLowerCase().includes(query.trim().toLowerCase())));

  $effect(() => {
    void loadTags();
    return latest.invalidate;
  });

  async function loadTags() {
    const current = latest.begin();
    loading = true;
    error = '';
    try {
      const result = await packages.containerTags(owner, repo, current.signal);
      if (current()) {
        image = result.image;
        tags = result.tags.filter((tag) => /^[A-Za-z0-9_][A-Za-z0-9_.-]{0,127}$/.test(tag));
      }
    } catch (e) {
      if (current()) error = toErrorMessage(e);
    } finally {
      if (current()) loading = false;
    }
  }

  async function copy(command: string) {
    try {
      await navigator.clipboard.writeText(command);
      toast.success(t('common.copied'));
    } catch (e) {
      toast.error(toErrorMessage(e));
    }
  }
</script>

{#if error}
  <ErrorBanner message={error} />
  <button type="button" class="btn-secondary" onclick={loadTags}>{t('common.retry')}</button>
{:else if loading}
  <LoadingState />
{:else if !tags.length}
  <p>{t('packages.no_images')}</p>
{:else if !visibleTags.length}
  <p>{t('common.no_items')}</p>
{:else}
  <ul class="image-list surface" aria-label={t('packages.images')}>
    {#each visibleTags as tag (tag)}
      {@const command = `docker pull ${host}/${image}:${tag}`}
      <li>
        <span><strong>{tag}</strong><code>{command}</code></span>
        <button type="button" class="btn-secondary btn-sm" onclick={() => copy(command)}
          aria-label={t('packages.copy_image_pull', { tag })}>{t('common.copy')}</button>
      </li>
    {/each}
  </ul>
{/if}

<style>
  .image-list { margin: 0; padding: 0; list-style: none; }
  li { display: flex; align-items: center; justify-content: space-between; gap: 12px; padding: 12px 16px; min-width: 0; }
  li + li { border-top: 1px solid var(--border); }
  code { display: block; margin-top: 4px; overflow-wrap: anywhere; }
</style>
