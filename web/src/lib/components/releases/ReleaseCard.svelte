<script lang="ts">
  // Release card — renders one release with badges, body preview, assets and
  // actions. Delete confirmation and asset download are self-contained
  // (API + toast); edit/browse links are built from owner/repo.
  import { pipelines, releases } from '$lib/api/client.svelte';
  import { createT, formatDate } from '$lib/i18n';
  import { toast } from '$lib/components/toast.svelte';
  import { toErrorMessage } from '$lib/utils/error';
  import { buildTreeHref } from '$lib/utils/repoUrls';
  import { renderMarkdown } from '$lib/utils/markdown';
  import type { Pipeline, Release } from '$lib/types/entities';
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import PipelineBadge from '$lib/components/PipelineBadge.svelte';
  import { createLatest } from '$lib/utils/latest';
  import type { ReleaseAsset } from '$lib/api/releases';

  interface Props {
    owner: string;
    repo: string;
    release: Release;
    assets: ReleaseAsset[];
    isLatest?: boolean;
    standalone?: boolean;
    /** When provided, enables the management actions and reloads after deletion. */
    onChanged?: () => void;
  }

  let { owner, repo, release, assets, isLatest = false, standalone = false, onChanged }: Props = $props();

  const t = createT();

  let confirmDelete = $state(false);
  let deleting = $state(false);
  let downloadingAssetId = $state<number | null>(null);
  let sourceRef = $derived(release.target_commitish || `refs/tags/${release.tag_name}`);
  let downloadingSource = $state(false);

  async function downloadSource(format: 'zip' | 'tar.gz') {
    downloadingSource = true;
    try {
      await releases.downloadSource(owner, repo, release.id, format);
    } catch (e) {
      toast.error(toErrorMessage(e, t('releases.download_failed', 'Download failed')));
    } finally {
      downloadingSource = false;
    }
  }
  let permalink = $derived(
    !release.is_draft && !['.', '..'].includes(release.tag_name)
      ? `/${encodeURIComponent(owner)}/${encodeURIComponent(repo)}/releases/tag/${encodeURIComponent(release.tag_name)}`
      : null,
  );
  const latest = createLatest();
  let showRuns = $state(false);
  let loadingRuns = $state(false);
  let runsError = $state('');
  let releaseRuns = $state<Pick<Pipeline, 'id' | 'status'>[]>([]);

  $effect(() => {
    owner;
    repo;
    release.id;
    showRuns = false;
    return latest.invalidate;
  });

  async function toggleRuns() {
    showRuns = !showRuns;
    if (!showRuns) return;
    const current = latest.begin();
    loadingRuns = true;
    runsError = '';
    try {
      const result = await pipelines.listForRelease(owner, repo, release.id, current.signal);
      if (current()) releaseRuns = result;
    } catch (e) {
      if (current()) runsError = toErrorMessage(e);
    } finally {
      if (current()) loadingRuns = false;
    }
  }

  function buildEditReleaseLink(id: number) {
    return `/${owner}/${repo}/releases/edit/${id}`;
  }

  function formatBytes(size: number): string {
    if (size < 1024) return `${size} B`;
    if (size < 1024 * 1024) return `${(size / 1024).toFixed(1)} KB`;
    return `${(size / (1024 * 1024)).toFixed(1)} MB`;
  }

  async function handleDelete() {
    try {
      deleting = true;
      await releases.delete(owner, repo, release.id);
      toast.success(t('releases.deleted', 'Release deleted'));
      onChanged?.();
    } catch (e: unknown) {
      toast.error(toErrorMessage(e, t('errors.delete_failed', 'Delete failed')));
    } finally {
      deleting = false;
    }
  }

  async function handleAssetDownload(asset: ReleaseAsset) {
    try {
      downloadingAssetId = asset.id;
      await releases.downloadAsset(owner, repo, asset.id, asset.filename);
    } catch (e: unknown) {
      toast.error(toErrorMessage(e, t('releases.download_failed', 'Download failed')));
    } finally {
      downloadingAssetId = null;
    }
  }
</script>

<div class="release-card surface">
  <div class="release-header">
    <div class="tag-section">
      <span class="tag-badge">🏷 {release.tag_name}</span>
      {#if isLatest}
        <span class="badge latest">{t('releases.latest')}</span>
      {/if}
      {#if release.is_prerelease}
        <span class="badge prerelease">{t('releases.prerelease')}</span>
      {/if}
      {#if release.is_draft}
        <span class="badge draft">{t('releases.draft')}</span>
      {/if}
    </div>
  </div>

  {#if standalone}
    <h1 class="release-title">{release.title}</h1>
  {:else}
    <h2 class="release-title">
      {#if permalink}<a href={permalink}>{release.title}</a>
      {:else}{release.title}{/if}
    </h2>
  {/if}

  {#if release.body}
    <div class="release-body markdown-body">{@html renderMarkdown(release.body)}</div>
  {/if}

  <div class="release-meta">
    <span class="release-date">{t('releases.created', { date: formatDate(release.created_at || '') })}</span>
  </div>

  {#if assets.length}
    <div class="asset-list" aria-label={t('releases.assets_label')}>
      {#each assets as asset (asset.id)}
        <button
          type="button"
          class="asset-link"
          onclick={() => handleAssetDownload(asset)}
          disabled={downloadingAssetId === asset.id}
        >
          <span class="asset-name">{asset.filename}</span>
          <span class="asset-meta">{formatBytes(asset.size)} · {t('releases.download_count', { count: asset.download_count || 0 })}</span>
        </button>
      {/each}
    </div>
  {/if}

  <div class="release-actions">
    <a href={buildTreeHref(owner, repo, sourceRef, '')} class="action-link">{t('releases.browse_files')}</a>
    {#if !release.is_draft}
      <button type="button" class="action-link" disabled={downloadingSource} onclick={() => downloadSource('zip')}>{t('releases.source_zip')}</button>
      <button type="button" class="action-link" disabled={downloadingSource} onclick={() => downloadSource('tar.gz')}>{t('releases.source_targz')}</button>
      <button type="button" class="action-link" aria-expanded={showRuns} onclick={toggleRuns}>{t('releases.build_artifacts')}</button>
    {/if}
    {#if onChanged}
      <a href={buildEditReleaseLink(release.id)} class="action-link">{t('releases.edit')}</a>
      {#if confirmDelete}
        <div class="delete-confirm">
          <span>{t('releases.confirm_delete')}</span>
          <button class="btn-danger" onclick={handleDelete} disabled={deleting}>
            {deleting ? '...' : t('common.delete')}
          </button>
          <button class="btn-secondary" onclick={() => (confirmDelete = false)}>{t('common.cancel')}</button>
        </div>
      {:else}
        <button class="action-link danger" onclick={() => (confirmDelete = true)}>{t('releases.delete')}</button>
      {/if}
    {/if}
  </div>
  {#if showRuns}
    <div class="release-runs">
      {#if loadingRuns}
        <p role="status">{t('common.loading')}</p>
      {:else if runsError}
        <ErrorBanner message={runsError} />
      {:else if releaseRuns.length}
        {#each releaseRuns as run (run.id)}
          <div class="release-run">
            <PipelineBadge status={run.status} />
            <a href={`/${owner}/${repo}/pipelines?run=${run.id}#artifacts`}>{t('pipeline.detail_title', { id: run.id })}</a>
          </div>
        {/each}
      {:else}
        <p>{t('releases.no_tag_runs')}</p>
      {/if}
    </div>
  {/if}
</div>

<style>
  .release-card {
    padding: 20px;
  }

  .release-runs { padding-top: 8px; }
  .release-run { display: flex; align-items: center; gap: 10px; margin-top: 8px; }

  .release-header {
    margin-bottom: 12px;
  }

  .tag-section {
    display: flex;
    align-items: center;
    gap: 8px;
    flex-wrap: wrap;
  }

  .tag-badge {
    font-size: 14px;
    font-weight: 600;
    color: var(--text-primary);
  }

  .badge {
    padding: 2px 8px;
    border-radius: 10px;
    font-size: 12px;
    font-weight: 600;
  }

  .badge.latest {
    background: var(--green-dim);
    color: var(--text-on-accent);
  }

  .badge.prerelease {
    background: var(--yellow-dim);
    color: var(--text-on-accent);
  }

  .badge.draft {
    background: var(--bg-tertiary);
    color: var(--text-muted);
    border: 1px solid var(--border);
  }

  .release-title {
    font-size: 18px;
    font-weight: 600;
    margin-bottom: 8px;
  }

  .release-body {
    font-size: 14px;
    color: var(--text-secondary);
    line-height: 1.6;
    margin-bottom: 12px;
  }

  .release-meta {
    font-size: 13px;
    color: var(--text-muted);
    margin-bottom: 12px;
  }

  .asset-list {
    display: flex;
    flex-direction: column;
    gap: 6px;
    margin-bottom: 12px;
    padding: 10px 12px;
    background: var(--bg-primary);
    border: 1px solid var(--border);
    border-radius: var(--radius);
  }

  .asset-link {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 16px;
    width: 100%;
    padding: 0;
    border: 0;
    background: none;
    color: var(--text-primary);
    text-decoration: none;
    font-size: 13px;
    cursor: pointer;
    text-align: left;
  }

  .asset-link:hover .asset-name {
    color: var(--accent);
    text-decoration: underline;
  }

  .asset-link:disabled {
    cursor: wait;
    opacity: 0.65;
  }

  .asset-name {
    min-width: 0;
    overflow-wrap: anywhere;
    font-weight: 500;
  }

  .asset-meta {
    flex-shrink: 0;
    color: var(--text-muted);
    font-size: 12px;
  }

  .release-actions {
    display: flex;
    align-items: center;
    gap: 12px;
    flex-wrap: wrap;
  }

  .action-link {
    font-size: 13px;
    color: var(--accent);
    background: none;
    border: none;
    padding: 0;
    cursor: pointer;
  }
  .action-link:hover { text-decoration: underline; }
  .action-link.danger { color: var(--red); }

  .delete-confirm {
    display: flex;
    align-items: center;
    gap: 8px;
    font-size: 13px;
  }
  .delete-confirm span { color: var(--text-secondary); }

  @media (max-width: 600px) {
    .release-actions {
      flex-direction: column;
      align-items: flex-start;
    }

    .delete-confirm {
      flex-direction: column;
      align-items: flex-start;
    }
  }
</style>
