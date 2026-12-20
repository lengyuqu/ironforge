<script lang="ts">
  import { page } from '$app/state';
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import EmptyState from '$lib/components/EmptyState.svelte';
  import LoadingState from '$lib/components/LoadingState.svelte';
  import Modal from '$lib/components/Modal.svelte';
  import {
    mcpRegistry,
    type McpServerDetail,
    type McpServerSummary,
    type McpVersionManifest,
    type ResolvedMcpServer,
  } from '$lib/api/registries';
  import { createT, formatDate } from '$lib/i18n';
  import { toErrorMessage } from '$lib/utils/error';
  import { createLatest } from '$lib/utils/latest';

  const t = createT();
  const latest = createLatest();

  const owner = $derived(page.params.owner!);
  const repo = $derived(page.params.repo!);

  let servers = $state<McpServerSummary[]>([]);
  let loading = $state(true);
  let error = $state('');

  let publishOpen = $state(false);
  let manifestText = $state('');
  let publishing = $state(false);
  let publishError = $state('');
  let publishNotice = $state('');

  let detail = $state<McpServerDetail | null>(null);
  let detailLoading = $state(false);
  let detailError = $state('');
  let versionManifest = $state<McpVersionManifest | null>(null);
  let constraint = $state('');
  let resolved = $state<ResolvedMcpServer | null>(null);
  let resolveError = $state('');
  let resolving = $state(false);

  $effect(() => {
    void load(owner, repo);
    return latest.invalidate;
  });

  async function load(reqOwner: string, reqRepo: string) {
    const isCurrent = latest.begin();
    loading = true;
    error = '';
    try {
      const result = await mcpRegistry.list(reqOwner, reqRepo);
      if (isCurrent()) servers = result.servers;
    } catch (e) {
      if (isCurrent()) error = toErrorMessage(e, t('registry.load_failed'));
    } finally {
      if (isCurrent()) loading = false;
    }
  }

  async function publish(event: SubmitEvent) {
    event.preventDefault();
    if (!manifestText.trim()) {
      publishError = t('registry.manifest_required');
      return;
    }
    let parsed: unknown;
    try {
      parsed = JSON.parse(manifestText);
    } catch {
      publishError = t('registry.manifest_invalid');
      return;
    }
    try {
      publishing = true;
      publishError = '';
      publishNotice = '';
      const outcome = await mcpRegistry.publish(owner, repo, parsed);
      publishNotice = outcome.existing ? t('registry.publish_existing') : t('registry.published');
      manifestText = '';
      await load(owner, repo);
    } catch (e) {
      publishError = toErrorMessage(e, t('registry.publish_failed'));
    } finally {
      publishing = false;
    }
  }

  async function openDetail(server: McpServerSummary) {
    detailError = '';
    versionManifest = null;
    resolved = null;
    resolveError = '';
    try {
      detailLoading = true;
      detail = await mcpRegistry.get(owner, repo, server.name);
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
      versionManifest = await mcpRegistry.version(owner, repo, detail.name, version);
    } catch (e) {
      detailError = toErrorMessage(e, t('registry.loading_failed'));
    }
  }

  /** Resolve a semantic-version constraint to one exact, non-yanked version. */
  async function resolveConstraint(event: SubmitEvent) {
    event.preventDefault();
    if (!detail) return;
    try {
      resolving = true;
      resolveError = '';
      resolved = await mcpRegistry.resolve(owner, repo, detail.name, constraint.trim());
    } catch (e) {
      resolveError = toErrorMessage(e, t('registry.mcp_resolve_failed'));
      resolved = null;
    } finally {
      resolving = false;
    }
  }
</script>

<svelte:head>
  <title>{t('registry.repo_mcp_title')} · {owner}/{repo} · IronForge</title>
</svelte:head>

<div class="registry-page">
  <header class="page-header">
    <h1>{t('registry.repo_mcp_title')}</h1>
    <button type="button" class="btn btn-primary" onclick={() => (publishOpen = !publishOpen)}>
      {t('registry.publish_mcp')}
    </button>
  </header>

  <p class="hint">{t('registry.mcp_hint')}</p>

  {#if error}
    <ErrorBanner message={error} />
  {/if}

  {#if publishOpen}
    <section class="settings-section">
      {#if publishError}<ErrorBanner message={publishError} />{/if}
      {#if publishNotice}<p class="notice">{publishNotice}</p>{/if}
      <form onsubmit={publish}>
        <label class="manifest-label">
          {t('registry.publish_mcp_manifest')}
          <textarea bind:value={manifestText} rows="10" placeholder={t('registry.publish_mcp_hint')} disabled={publishing}></textarea>
        </label>
        <button type="submit" class="btn btn-primary" disabled={publishing}>
          {publishing ? t('registry.publishing') : t('registry.publish')}
        </button>
      </form>
    </section>
  {/if}

  {#if loading}
    <LoadingState />
  {:else if servers.length === 0}
    <EmptyState title={t('registry.repo_mcp_empty')} />
  {:else}
    <ul class="entry-list">
      {#each servers as server (server.name)}
        <li class="entry surface">
          <div class="entry-head">
            <button type="button" class="link-button" onclick={() => openDetail(server)}>{server.name}</button>
            {#if server.latest_version}<span class="entry-version">v{server.latest_version}</span>{/if}
            <span class="ownership-pill" title={t('registry.unverified_hint')}>{server.ownership}</span>
          </div>
          <p class="entry-desc">{server.description || t('common.no_description')}</p>
          <div class="entry-meta">{t('common.updated', { date: formatDate(server.updated_at) })}</div>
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
      <p class="entry-meta">{t('registry.unverified_hint')}</p>

      <form class="resolve-form" onsubmit={resolveConstraint}>
        <label>
          {t('registry.mcp_resolve_label')}
          <input bind:value={constraint} placeholder="^1.2" aria-label={t('registry.mcp_resolve_label')} />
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
          <span class="meta"><code>{resolved.digest}</code></span>
        </p>
      {/if}
      <table>
        <thead>
          <tr>
            <th>{t('registry.version')}</th>
            <th>{t('registry.digest')}</th>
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
              <td><code>{version.digest?.slice(0, 19) ?? '—'}</code></td>
              <td>{formatDate(version.created_at)}</td>
              <td class="actions">
                <button type="button" class="btn btn-sm btn-secondary" onclick={() => openVersion(version.version)}>
                  {t('common.view')}
                </button>
              </td>
            </tr>
          {/each}
        </tbody>
      </table>

      {#if versionManifest}
        <section class="manifest">
          <h3>{versionManifest.name} v{versionManifest.version}</h3>
          <pre class="manifest-json">{JSON.stringify(versionManifest.manifest, null, 2)}</pre>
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
    margin-bottom: 12px;
  }

  .page-header h1 {
    margin: 0;
  }

  .hint {
    margin: 0 0 20px;
    color: var(--text-muted);
    font-size: 13px;
  }

  .manifest-label {
    display: flex;
    flex-direction: column;
    gap: 6px;
    margin-bottom: 12px;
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
  .entry-meta {
    color: var(--text-secondary);
    font-size: 12px;
  }

  .entry-desc {
    margin: 6px 0;
    color: var(--text-secondary);
  }

  .ownership-pill {
    padding: 1px 8px;
    border-radius: 999px;
    font-size: 11px;
    background: rgba(210, 153, 34, 0.15);
    color: var(--yellow, #d29922);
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
    text-align: right;
  }

  .yanked {
    margin-left: 6px;
    font-size: 11px;
    color: var(--red);
  }

  .manifest {
    margin-top: 20px;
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

  .manifest-json {
    max-height: 360px;
    overflow: auto;
    padding: 12px;
    background: var(--bg-primary);
    border: 1px solid var(--border);
    border-radius: var(--radius);
    font-size: 12px;
  }
</style>
