<script lang="ts">
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import { packages, type PackageVersionResponse } from '$lib/api/client.svelte';
  import { toErrorMessage } from '$lib/utils/error';
  import { createT } from '$lib/i18n';
  import { toast } from '$lib/components/toast.svelte';
  import { encodeRepoPath } from '$lib/utils/repoUrls';

  const t = createT();

  let {
    owner,
    repo,
    format,
    name,
    packageName,
    versions,
    onRefresh,
    canWrite = false,
    supportsYank = false,
  }: {
    owner: string;
    repo: string;
    format: string;
    /** URL 参数中的包名（scoped 名可能含编码斜杠） */
    name: string;
    /** 显示用包名 */
    packageName: string;
    versions: PackageVersionResponse[];
    onRefresh: () => void | Promise<void>;
    canWrite?: boolean;
    supportsYank?: boolean;
  } = $props();

  let deletingVersion = $state<string | null>(null);
  let yankingVersion = $state<string | null>(null);
  let confirmDelete = $state<string | null>(null);
  let error = $state('');

  function getInstallCommand(ver: string): string {
    const f = format.toLowerCase();
    if (f === 'npm') return `npm install ${name}@${ver}`;
    if (f === 'pypi') return `pip install ${name}==${ver}`;
    if (f === 'maven') return `<version>${ver}</version>`;
    if (f === 'nuget') return `dotnet add package ${name} --version ${ver}`;
    if (f === 'rubygems') return `gem install ${name} --version ${ver}`;
    if (f === 'go')
      return `GOPROXY=<IronForge URL>/api/v1/repos/${owner}/${repo}/packages/go go get ${name}@${ver}`;
    if (f === 'helm') return `helm install my-release ${name} --version ${ver}`;
    if (f === 'composer') return `composer require ${name}:${ver}`;
    return `# install ${name} ${ver}`;
  }

  async function copy(value: string) {
    try {
      await navigator.clipboard.writeText(value);
      toast.success(t('common.copied'));
    } catch (e) {
      toast.error(toErrorMessage(e));
    }
  }

  function versionHref(version: string) {
    return `/${owner}/${repo}/packages/${encodeURIComponent(format)}/${encodeRepoPath(name)}?version=${encodeURIComponent(version)}`;
  }

  function formatSize(size?: number): string {
    if (!Number.isFinite(size)) return '';
    const units = ['B', 'KB', 'MB', 'GB'];
    let value = Number(size);
    let unit = 0;
    while (value >= 1024 && unit < units.length - 1) {
      value /= 1024;
      unit += 1;
    }
    return `${value >= 10 || unit === 0 ? value.toFixed(0) : value.toFixed(1)} ${units[unit]}`;
  }

  function packageDownloadUrl(ver: string, filename: string): string {
    return packages.downloadUrl(owner, repo, format, name, ver, filename);
  }

  async function handleDeleteVersion(version: string) {
    if (!canWrite || deletingVersion) return;
    deletingVersion = version;
    error = '';
    try {
      await packages.delete(owner, repo, format, name, version);
      confirmDelete = null;
      await onRefresh();
    } catch (e) {
      error = toErrorMessage(e, t('errors.delete_failed'));
    } finally {
      deletingVersion = null;
    }
  }

  /** Withdraw or restore a version. A yanked version stays downloadable by
   * exact version but is hidden from resolution, which is why it is a
   * separate action from deleting it. */
  async function handleYank(version: PackageVersionResponse) {
    if (!canWrite || !supportsYank || yankingVersion) return;
    const next = !version.is_yanked;
    try {
      yankingVersion = version.version;
      error = '';
      await packages.yank(owner, repo, format, name, version.version, next);
      await onRefresh();
    } catch (e) {
      error = toErrorMessage(e, t('packages.yank_failed'));
    } finally {
      yankingVersion = null;
    }
  }
</script>

{#if error}
  <ErrorBanner message={error} />
{/if}

<div class="versions-section">
  <h2>{t('packages.version')}</h2>
  {#each versions as version (version.id)}
    <div class="version-card surface">
      <div class="version-header">
        <a class="version-name" href={versionHref(version.version)}>{version.version.startsWith('v') ? version.version : `v${version.version}`}</a>
        <div class="version-actions">
          {#if version.is_yanked}
            <span class="yanked-pill">{t('packages.yanked')}</span>
          {/if}
          <button type="button" class="copy-btn" onclick={() => copy(new URL(versionHref(version.version), window.location.origin).href)}>
            {t('packages.copy_version_link')}
          </button>
          {#if format.toLowerCase() !== 'cargo' && format.toLowerCase() !== 'docker'}
            <button type="button" class="copy-btn" onclick={() => copy(getInstallCommand(version.version))}>
              {t('common.copy')} {t('packages.install')}
            </button>
          {/if}
          {#if canWrite && supportsYank}
            <button
              type="button"
              class="copy-btn"
              disabled={yankingVersion !== null}
              onclick={() => handleYank(version)}
            >
              {yankingVersion === version.version
                ? t('packages.yanking')
                : version.is_yanked
                  ? t('packages.unyank')
                  : t('packages.yank')}
            </button>
          {/if}
          {#if canWrite}
            <button type="button" class="danger-btn" onclick={() => (confirmDelete = version.version)}>
              {t('common.delete')}
            </button>
          {/if}
        </div>
      </div>

      {#if version.files && version.files.length > 0}
        <div class="version-files">
          {#each version.files as file (file.id)}
            <div class="file-row">
              <a class="file-link" href={packageDownloadUrl(version.version, file.filename)}>
                <span>{file.filename}</span>
                {#if file.size !== undefined}<span class="file-size">{formatSize(file.size)}</span>{/if}
              </a>
              {#if file.sha256}
                {@const checksum = file.sha256}
                <button type="button" class="copy-btn" title={checksum} onclick={() => copy(checksum)}
                  aria-label={t('packages.copy_checksum', { filename: file.filename })}>SHA-256</button>
              {/if}
            </div>
          {/each}
        </div>
      {/if}

      {#if canWrite && confirmDelete === version.version}
        <div class="delete-confirm">
          <span>
            {t('packages.delete_confirm', { name: packageName, version: version.version }) ||
              `Delete ${packageName} ${version.version}?`}
          </span>
          <button type="button" class="danger-btn" disabled={deletingVersion !== null} onclick={() => handleDeleteVersion(version.version)}>
            {t('common.delete')}
          </button>
          <button
            type="button"
            class="secondary-btn"
            disabled={deletingVersion !== null}
            onclick={() => (confirmDelete = null)}
          >
            {t('common.cancel')}
          </button>
        </div>
      {/if}
    </div>
  {/each}
</div>

<style>

  .versions-section {
    display: flex;
    flex-direction: column;
    gap: 12px;
  }

  .version-card {
    padding: 16px;
  }

  .version-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    flex-wrap: wrap;
  }

  .version-name {
    font-weight: 600;
    font-size: 15px;
  }

  .version-actions {
    display: flex;
    gap: 8px;
  }

  .copy-btn {
    padding: 4px 12px;
    background: var(--bg-primary);
    border: 1px solid var(--border);
    border-radius: var(--radius);
    font-size: 12px;
    cursor: pointer;
    color: var(--text-primary);
  }

  .copy-btn:hover {
    border-color: var(--accent);
    color: var(--accent);
  }

  .yanked-pill {
    align-self: center;
    padding: 1px 8px;
    border-radius: 999px;
    font-size: 11px;
    background: color-mix(in srgb, var(--yellow, #d29922) 18%, transparent);
    color: var(--yellow, #d29922);
  }

  .danger-btn {
    padding: 4px 12px;
    background: color-mix(in srgb, var(--red) 10%, transparent);
    border: 1px solid color-mix(in srgb, var(--red) 40%, transparent);
    border-radius: var(--radius);
    font-size: 12px;
    cursor: pointer;
    color: var(--red);
  }

  .danger-btn:hover {
    background: color-mix(in srgb, var(--red) 20%, transparent);
  }

  .secondary-btn {
    padding: 4px 12px;
    background: var(--bg-primary);
    border: 1px solid var(--border);
    border-radius: var(--radius);
    font-size: 12px;
    cursor: pointer;
    color: var(--text-primary);
  }

  .version-files {
    display: flex;
    flex-direction: column;
    gap: 6px;
    margin-top: 12px;
  }

  .file-link {
    display: flex;
    flex: 1;
    justify-content: space-between;
    gap: 12px;
    padding: 6px 10px;
    background: var(--bg-primary);
    border: 1px solid var(--border);
    border-radius: var(--radius);
    font-size: 13px;
    color: var(--accent);
    text-decoration: none;
  }
  .file-row { display: flex; flex-wrap: wrap; gap: 8px; }
  .file-link span:first-child { overflow-wrap: anywhere; min-width: 0; }

  .file-link:hover {
    text-decoration: underline;
  }

  .file-size {
    color: var(--text-muted);
  }

  .delete-confirm {
    display: flex;
    align-items: center;
    gap: 12px;
    margin-top: 12px;
    padding: 10px 12px;
    background: color-mix(in srgb, var(--red) 8%, transparent);
    border: 1px solid color-mix(in srgb, var(--red) 35%, transparent);
    border-radius: var(--radius);
    font-size: 13px;
    flex-wrap: wrap;
  }

</style>
