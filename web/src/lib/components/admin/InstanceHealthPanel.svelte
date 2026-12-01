<script lang="ts">
  import { withBackendBase } from '$lib/api/_base.svelte';
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import LoadingState from '$lib/components/LoadingState.svelte';
  import { createT, formatDateTime } from '$lib/i18n';
  import { createLatest } from '$lib/utils/latest';

  interface HealthReport {
    status: string;
    version?: string;
    checks: Record<string, string>;
  }

  const latest = createLatest();
  const t = createT();
  let report = $state<HealthReport | null>(null);
  let checkedAt = $state('');
  let loading = $state(true);
  let failed = $state(false);

  $effect(() => {
    void load();
    return latest.invalidate;
  });

  async function load() {
    const isCurrent = latest.begin();
    loading = true;
    failed = false;
    try {
      const response = await fetch(withBackendBase('/health'), { cache: 'no-store', signal: isCurrent.signal });
      if (!response.ok && response.status !== 503) throw new Error(`HTTP ${response.status}`);
      const data: HealthReport = await response.json();
      if (typeof data.status !== 'string' || !data.checks || typeof data.checks !== 'object'
        || Array.isArray(data.checks) || Object.values(data.checks).some((status) => typeof status !== 'string')) {
        throw new Error('Invalid health response');
      }
      if (!isCurrent()) return;
      report = data;
      checkedAt = new Date().toISOString();
    } catch {
      if (isCurrent()) failed = true;
    } finally {
      if (isCurrent()) loading = false;
    }
  }
</script>

<section class="health-panel surface" aria-labelledby="instance-health-title">
  <div class="health-header">
    <h2 id="instance-health-title">{t('admin.health.title')}</h2>
    <button type="button" class="btn-outline btn-sm" onclick={load} disabled={loading}>
      {t('admin.health.refresh')}
    </button>
  </div>

  {#if failed}<ErrorBanner message={t('admin.health.load_failed')} />{/if}
  {#if loading && !report}<LoadingState />{/if}
  {#if report}
    <div class="summary">
      <span class="status" class:healthy={report.status === 'ok'} class:degraded={report.status === 'degraded'} class:error={report.status === 'unhealthy'} role="status">
        {t(`admin.health.status.${report.status}`, report.status)}
      </span>
      {#if report.version}<span>{t('admin.health.version', { version: report.version })}</span>{/if}
      <span>{t('admin.health.checked', { time: formatDateTime(checkedAt) })}</span>
    </div>
    <dl class="check-grid">
      {#each Object.entries(report.checks) as [name, status] (name)}
        <div>
          <dt>{t(`admin.health.checks.${name}`, name)}</dt>
          <dd class:error={status === 'error'}>{t(`admin.health.status.${status}`, status)}</dd>
        </div>
      {/each}
    </dl>
  {/if}
</section>

<style>
  .health-panel { padding: 16px; margin-bottom: 16px; }
  .health-header, .summary { display: flex; flex-wrap: wrap; align-items: center; gap: 8px; }
  .health-header { justify-content: space-between; margin-bottom: 12px; }
  h2 { margin: 0; font-size: 1.05rem; }
  .summary { color: var(--text-secondary); font-size: 13px; }
  .status { font-weight: 600; }
  .healthy { color: var(--green); }
  .degraded { color: var(--yellow); }
  .error { color: var(--red); }
  .check-grid { display: grid; grid-template-columns: repeat(auto-fit, minmax(min(10rem, 100%), 1fr)); gap: 8px; margin: 12px 0 0; }
  .check-grid div { padding: 8px 10px; border: 1px solid var(--border); border-radius: var(--radius); }
  dt { color: var(--text-secondary); font-size: 12px; }
  dd { margin: 3px 0 0; font-weight: 600; }
</style>
