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
  } from '$lib/api/registries';
  import { createT, formatDate } from '$lib/i18n';
  import { toErrorMessage } from '$lib/utils/error';
  import { createLatest } from '$lib/utils/latest';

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
      manifest = await skillRegistry.version(owner, repo, detail.name, version);
      content = await skillRegistry.content(owner, repo, detail.name, version);
    } catch (e) {
      detailError = toErrorMessage(e, t('registry.loading_failed'));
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
                <a class="btn btn-sm btn-outline" href={skillRegistry.archiveUrl(owner, repo, detail.name, version.version)}>
                  {t('registry.download_archive')}
                </a>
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
          <p class="entry-digest"><code>{manifest.content_digest}</code></p>
          {#if content}
            <pre class="skill-md">{content.text}</pre>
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
</style>