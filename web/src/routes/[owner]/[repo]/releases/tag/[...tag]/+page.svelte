<script lang="ts">
  import { page } from '$app/state';
  import { ApiError } from '$lib/api/_base.svelte';
  import { releases, type ReleaseAsset } from '$lib/api/releases';
  import EmptyState from '$lib/components/EmptyState.svelte';
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import LoadingState from '$lib/components/LoadingState.svelte';
  import ReleaseCard from '$lib/components/releases/ReleaseCard.svelte';
  import { createT } from '$lib/i18n';
  import { getUser, isAuthReady } from '$lib/stores/auth.svelte';
  import type { Release } from '$lib/types/entities';
  import { toErrorMessage } from '$lib/utils/error';
  import { createLatest } from '$lib/utils/latest';

  const t = createT();
  const latest = createLatest();
  const selection = $derived({
    owner: page.params.owner!,
    repo: page.params.repo!,
    tag: page.params.tag ?? '',
    viewer: getUser()?.id,
  });
  const releasesHref = $derived(`/${encodeURIComponent(selection.owner)}/${encodeURIComponent(selection.repo)}/releases`);
  let release = $state<Release | null>(null);
  let assets = $state<ReleaseAsset[]>([]);
  let error = $state('');
  let assetError = $state('');
  let loading = $state(true);
  let assetsLoading = $state(false);

  $effect(() => {
    if (!isAuthReady()) return;
    void load(selection);
    return latest.invalidate;
  });

  async function load({ owner, repo, tag }: typeof selection) {
    const current = latest.begin();
    const options = { signal: current.signal };
    release = null;
    assets = [];
    error = '';
    assetError = '';
    assetsLoading = false;
    loading = Boolean(tag);
    if (!tag) return;
    try {
      const item = await releases.publishedByTag(owner, repo, tag, options);
      if (!current() || item.is_draft) return;
      release = item;
      loading = false;
      assetsLoading = true;
      try {
        const items = await releases.listAssets(owner, repo, item.id, options);
        if (current()) assets = items;
      } catch (e) {
        if (current()) assetError = toErrorMessage(e, t('releases.assets_failed'));
      }
    } catch (e) {
      if (current() && !(e instanceof ApiError && e.status === 404)) {
        error = toErrorMessage(e, t('errors.load_failed'));
      }
    } finally {
      if (current()) {
        loading = false;
        assetsLoading = false;
      }
    }
  }
</script>

<svelte:head>
  <title>{release?.title ?? selection.tag} · {t('releases.title')} · IronForge</title>
</svelte:head>

<a class="back-link" href={releasesHref}>{t('releases.back_to_releases')}</a>

{#if loading}
  <LoadingState />
{:else if error}
  <ErrorBanner message={error}>
    <button class="btn-outline btn-sm" type="button" onclick={() => load(selection)}>{t('common.retry')}</button>
  </ErrorBanner>
{:else if release}
  <ReleaseCard owner={selection.owner} repo={selection.repo} {release} {assets} standalone />
  {#if assetsLoading}<LoadingState compact />{/if}
  {#if assetError}
    <ErrorBanner message={assetError}>
      <button class="btn-outline btn-sm" type="button" onclick={() => load(selection)}>{t('common.retry')}</button>
    </ErrorBanner>
  {/if}
{:else}
  <EmptyState title={t('releases.not_found')} />
{/if}

<style>
  .back-link { display: inline-block; margin-bottom: 12px; }
</style>
