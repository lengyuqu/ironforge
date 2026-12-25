<script lang="ts">
  import { page } from '$app/state';
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import EmptyState from '$lib/components/EmptyState.svelte';
  import LoadingState from '$lib/components/LoadingState.svelte';
  import Modal from '$lib/components/Modal.svelte';
  import {
    skillRegistry,
    type SkillDetail,
    type SkillSummary,
    type SkillVersionManifest,
    type SkillTextFile,
    type ResolvedSkill,
  } from '$lib/api/registries';
  import { createT, formatDate } from '$lib/i18n';
  import { toErrorMessage } from '$lib/utils/error';
  import { createLatest } from '$lib/utils/latest';
  import { downloadApiFile } from '$lib/api/_base.svelte';

  const t = createT();
  const latest = createLatest();

  const owner = $derived(page.params.owner!);
  const repo = $derived(page.params.repo!);

  let skills = $state<SkillSummary[]>([]);
  let loading = $state(true);
  let error = $state('');

  let publishOpen = $state(false);
  let publishPath = $state('');
  let publishRef = $state('main');
  let publishVersion = $state('');
  let publishing = $state(false);
  let publishError = $state('');
  let publishNotice = $state('');

  let detail = $state<SkillDetail | null>(null);
  let detailLoading = $state(false);
  let detailError = $state('');
  let manifest = $state<SkillVersionManifest | null>(null);
  let content = $state<SkillTextFile | null>(null);
  /** The file opened inside the version view; null shows SKILL.md. */
  let openedFile = $state<SkillTextFile | null>(null);
  let openedPath = $state<string | null>(null);
  let fileLoading = $state(false);

  let constraint = $state('');
  let resolved = $state<ResolvedSkill | null>(null);
  let resolveError = $state('');
  let resolving = $state(false);
  let downloading = $state<string | null>(null);
  $effect(() => {
    void load(owner, repo);
    return latest.invalidate;
  });

  async function load(reqOwner: string, reqRepo: string) {
    const isCurrent = latest.begin();
    loading = true;
    error = '';
    try {
      const result = await skillRegistry.list(reqOwner, reqRepo);
      if (isCurrent()) skills = result.skills;
    } catch (e) {
      if (isCurrent()) error = toErrorMessage(e, t('registry.load_failed'));
    } finally {
      if (isCurrent()) loading = false;
    }
  }

  async function publish(event: SubmitEvent) {
    event.preventDefault();
    if (!publishRef.trim()) {
      publishError = t('registry.ref_required');
      return;
    }
    try {
      publishing = true;
      publishError = '';
      publishNotice = '';
      const outcome = await skillRegistry.publish(owner, repo, {
        path: publishPath.trim(),
        ref: publishRef.trim(),
        version: publishVersion.trim() || undefined,
      });
      publishNotice = outcome.existing ? t('registry.publish_existing') : t('registry.published');
      publishVersion = '';
      await load(owner, repo);
    } catch (e) {
      publishError = toErrorMessage(e, t('registry.publish_failed'));
    } finally {
      publishing = false;
    }
  }

  async function openDetail(skill: SkillSummary) {
    detailError = '';
    manifest = null;
    content = null;
    openedFile = null;
    openedPath = null;
    resolved = null;
    resolveError = '';
    try {
      detailLoading = true;
      detail = await skillRegistry.get(owner, repo, skill.name);
    } catch (e) {
      detailError = toErrorMessage(e, t('registry.loading_failed'));
    } finally {
      detailLoading = false;
    }
  }

  async function openVersion(version: string) {
    if (!detail) return;
    try {
      detailError = '';
      openedFile = null;
      openedPath = null;
      manifest = await skillRegistry.version(owner, repo, detail.name, version);
      content = await skillRegistry.content(owner, repo, detail.name, version);
    } catch (e) {
      detailError = toErrorMessage(e, t('registry.loading_failed'));
    }
  }

  /** Read one text file of the version on screen (at most 1 MiB server-side). */
  async function openFile(path: string) {
    if (!manifest) return;
    try {
      fileLoading = true;
      detailError = '';
      openedFile = await skillRegistry.file(
        owner,
        repo,
        manifest.name,
        manifest.version,
        path,
      );
      openedPath = path;
    } catch (e) {
      detailError = toErrorMessage(e, t('registry.file_failed'));
    } finally {
      fileLoading = false;
    }
  }

  /**
   * Download the bundle through the API client rather than a bare link: a
   * plain href skipped both the `/api/v1` prefix and the session header, so a
   * private repository's archive could not be fetched.
   */
  async function downloadArchive(version: string) {
    if (!detail) return;
    try {
      downloading = version;
      detailError = '';
      await downloadApiFile(
        skillRegistry.archivePath(owner, repo, detail.name, version),
        `${detail.name}-${version}.tar.gz`,
      );
    } catch (e) {
      detailError = toErrorMessage(e, t('registry.download_failed'));
    } finally {
      downloading = null;
    }
  }

  /** Resolve a semantic-version constraint to one exact, non-yanked version. */
  async function resolveConstraint(event: SubmitEvent) {
    event.preventDefault();
    if (!detail) return;
    try {
      resolving = true;
      resolveError = '';
      resolved = await skillRegistry.resolve(owner, repo, detail.name, constraint.trim());
    } catch (e) {
      resolveError = toErrorMessage(e, t('registry.resolve_failed'));
      resolved = null;
    } finally {
      resolving = false;
    }
  }
</script>

<svelte:head>
  <title>{t('registry.repo_skills_title')} · {owner}/{repo} · IronForge</title>
</svelte:head>

<div class="registry-page">
  <header class="page-header">
    <h1>{t('registry.repo_skills_title')}</h1>
    <button type="button" class="btn btn-primary" onclick={() => (publishOpen = !publishOpen)}>
      {t('registry.publish_skill')}
    </button>
  </header>

  {#if error}
    <ErrorBanner message={error} />
  {/if}

  {#if publishOpen}
    <section class="settings-section">
      {#if publishError}<ErrorBanner message={publishError} />{/if}
      {#if publishNotice}<p class="notice">{publishNotice}</p>{/if}
      <form class="publish-form" onsubmit={publish}>
        <label>
          {t('registry.publish_skill_path')}
          <input bind:value={publishPath} placeholder="skills/reviewer" disabled={publishing} />
        </label>
        <label>
          {t('registry.publish_skill_ref')}
          <input bind:value={publishRef} placeholder="main" disabled={publishing} />
        </label>
        <label>
          {t('registry.publish_skill_version')}
          <input bind:value={publishVersion} placeholder="1.2.0" disabled={publishing} />
        </label>
        <button type="submit" class="btn btn-primary" disabled={publishing}>
          {publishing ? t('registry.publishing') : t('registry.publish')}
        </button>
      </form>
    </section>
  {/if}

  {#if loading}
    <LoadingState />
  {:else if skills.length === 0}
    <EmptyState title={t('registry.repo_skills_empty')} />
  {:else}
    <ul class="entry-list">
      {#each skills as skill (skill.name)}
        <li class="entry surface">
          <div class="entry-head">
            <button type="button" class="link-button" onclick={() => openDetail(skill)}>{skill.name}</button>
            {#if skill.latest_version}<span class="entry-version">v{skill.latest_version}</span>{/if}
            <span class="entry-count">{skill.version_count} {t('registry.versions')}</span>
          </div>
          <p class="entry-desc">{skill.description || t('common.no_description')}</p>
          <div class="entry-meta">{t('common.updated', { date: formatDate(skill.updated_at) })}</div>
        </li>
      {/each}
    </ul>
  {/if}
</div>

{#if detail || detailLoading}
  <Modal open class="modal-wide" title={detail?.name ?? t('registry.versions')} onClose={() => (detail = null)}>
    {#if detailError}<ErrorBanner message={detailError} />{/if}
    {#if detailLoading}
      <LoadingState compact />
    {:else if detail}
      <p class="entry-desc">{detail.description || t('common.no_description')}</p>

      <form class="resolve-form" onsubmit={resolveConstraint}>
        <label>
          {t('registry.resolve_label')}
          <input bind:value={constraint} placeholder="^1.2" aria-label={t('registry.resolve_label')} />
        </label>
        <button type="submit" class="btn btn-secondary" disabled={resolving}>
          {resolving ? t('registry.resolving') : t('registry.resolve')}
        </button>
      </form>
      {#if resolveError}<p class="resolve-error">{resolveError}</p>{/if}
      {#if resolved}
        <p class="resolve-result">
          <code>{resolved.constraint}</code> → <strong>v{resolved.version}</strong>
          {#if resolved.yanked}<span class="yanked">{t('registry.yanked')}</span>{/if}
          <span class="meta"><code>{resolved.content_digest}</code></span>
        </p>
      {/if}
      <table>
        <thead>
          <tr>
            <th>{t('registry.version')}</th>
            <th>{t('registry.commit')}</th>
            <th>{t('registry.created')}</th>
            <th></th>
          </tr>
        </thead>
        <tbody>
          {#each detail.versions as version (version.version)}
            <tr>
              <td>
                {version.version}
                {#if version.yanked}<span class="yanked">{t('registry.yanked')}</span>{/if}
              </td>
              <td><code>{version.commit?.slice(0, 10) ?? '—'}</code></td>
              <td>{formatDate(version.created_at)}</td>
              <td class="actions">
                <button type="button" class="btn btn-sm btn-secondary" onclick={() => openVersion(version.version)}>
                  {t('common.view')}
                </button>
                <button
                  type="button"
                  class="btn btn-sm btn-outline"
                  disabled={downloading === version.version}
                  onclick={() => downloadArchive(version.version)}
                >
                  {downloading === version.version
                    ? t('registry.downloading')
                    : t('registry.download_archive')}
                </button>
              </td>
            </tr>
          {/each}
        </tbody>
      </table>

      {#if manifest}
        <section class="manifest">
          <h3>{manifest.name} v{manifest.version}</h3>
          <p class="entry-meta">
            {manifest.source_verified ? t('registry.source_verified') : t('registry.source_unverified')}
          </p>
          <p class="entry-meta">
            {t('registry.source_from', {
              ref: manifest.source.git_ref,
              path: manifest.source.path || '/',
            })}
          </p>
          <p class="entry-digest"><code>{manifest.content_digest}</code></p>

          {#if manifest.files.length > 0}
            <div class="file-browser">
              <span class="file-browser-label">{t('registry.files')}</span>
              <ul class="file-list">
                {#each manifest.files as file (file.path)}
                  <li>
                    <button
                      type="button"
                      class="link-button"
                      class:active={openedPath === file.path}
                      disabled={fileLoading}
                      onclick={() => openFile(file.path)}
                    >
                      {file.path}
                    </button>
                    <span class="meta">{file.size} B</span>
                  </li>
                {/each}
              </ul>
            </div>
          {/if}

          {#if openedFile}
            <p class="entry-meta">
              <code>{openedFile.path}</code>
              <button type="button" class="link-button" onclick={() => { openedFile = null; openedPath = null; }}>
                {t('registry.show_skill_md')}
              </button>
            </p>
            <pre class="skill-md">{openedFile.content}</pre>
          {:else if content}
            <pre class="skill-md">{content.content}</pre>
          {/if}
        </section>
      {/if}
    {/if}
  </Modal>
{/if}

<style>
  .page-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    margin-bottom: 20px;
  }

  .page-header h1 {
    margin: 0;
  }

  .publish-form {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(170px, 1fr));
    align-items: end;
    gap: 12px;
  }

  .publish-form label {
    display: flex;
    flex-direction: column;
    gap: 6px;
    font-size: 13px;
    font-weight: 600;
    color: var(--text-secondary);
  }

  .notice {
    margin: 0 0 12px;
    color: var(--green);
  }

  .entry-list {
    display: flex;
    flex-direction: column;
    gap: 12px;
    margin: 0;
    padding: 0;
    list-style: none;
  }

  .entry {
    padding: 14px 16px;
  }

  .entry-head {
    display: flex;
    align-items: center;
    gap: 10px;
    flex-wrap: wrap;
  }

  .link-button {
    padding: 0;
    border: none;
    background: none;
    color: var(--accent);
    font: inherit;
    font-weight: 600;
    cursor: pointer;
  }

  .entry-version,
  .entry-count,
  .entry-meta {
    color: var(--text-secondary);
    font-size: 12px;
  }

  .entry-desc {
    margin: 6px 0;
    color: var(--text-secondary);
  }

  .entry-digest {
    font-size: 11px;
    color: var(--text-muted);
    overflow-wrap: anywhere;
  }

  table {
    width: 100%;
    border-collapse: collapse;
  }

  th,
  td {
    padding: 8px 10px;
    border-bottom: 1px solid var(--border);
    text-align: left;
  }

  th {
    font-size: 12px;
    color: var(--text-secondary);
    text-transform: uppercase;
  }

  .actions {
    display: flex;
    gap: 8px;
    justify-content: flex-end;
  }

  .yanked {
    margin-left: 6px;
    font-size: 11px;
    color: var(--red);
  }

  .manifest {
    margin-top: 20px;
  }

  .skill-md {
    max-height: 320px;
    overflow: auto;
    padding: 12px;
    background: var(--bg-primary);
    border: 1px solid var(--border);
    border-radius: var(--radius);
    white-space: pre-wrap;
    font-size: 12px;
  }

  .file-browser {
    margin: 12px 0;
  }

  .file-browser-label {
    display: block;
    margin-bottom: 6px;
    font-size: 12px;
    font-weight: 600;
    color: var(--text-secondary);
    text-transform: uppercase;
  }

  .file-list {
    display: flex;
    flex-direction: column;
    gap: 2px;
    margin: 0;
    padding: 0;
    list-style: none;
    max-height: 160px;
    overflow: auto;
    font-size: 12px;
  }

  .file-list li {
    display: flex;
    justify-content: space-between;
    gap: 12px;
  }

  .link-button.active {
    color: var(--text-primary);
    font-weight: 600;
  }

  .resolve-form {
    display: flex;
    align-items: end;
    gap: 8px;
    margin: 12px 0;
  }

  .resolve-form label {
    display: flex;
    flex-direction: column;
    gap: 4px;
    font-size: 12px;
    color: var(--text-secondary);
  }

  .resolve-form input {
    width: 160px;
  }

  .resolve-result {
    display: flex;
    align-items: center;
    gap: 8px;
    flex-wrap: wrap;
    font-size: 13px;
  }

  .resolve-error {
    margin: 0;
    color: var(--red);
    font-size: 12px;
  }
</style>
