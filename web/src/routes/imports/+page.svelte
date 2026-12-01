<script lang="ts">
  import { toErrorMessage } from '$lib/utils/error';
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import LoadingState from '$lib/components/LoadingState.svelte';
  import EmptyState from '$lib/components/EmptyState.svelte';
  import { goto } from '$app/navigation';
  import { page } from '$app/state';
  import { imports, orgs, type ImportTask } from '$lib/api/client.svelte';
  import { isAuthReady, getUser } from '$lib/stores/auth.svelte';
  import type { Organization } from '$lib/types/entities';
  import { createT } from '$lib/i18n';
  import { createLatest } from '$lib/utils/latest';
  import ImportForm from '$lib/components/imports/ImportForm.svelte';
  import ImportTaskTable from '$lib/components/imports/ImportTaskTable.svelte';

  const t = createT();
  const latest = createLatest();
  const orgsLatest = createLatest();

  let taskList = $state<ImportTask[]>([]);
  let loading = $state(true);
  let error = $state('');

  let user = $derived(getUser());
  let preferredOwner = $derived(page.url.searchParams.get('owner') ?? '');
  let organizations = $state<Organization[]>([]);
  let orgsError = $state('');

  $effect(() => {
    if (!isAuthReady()) return;
    if (!user) {
      goto('/login');
      return;
    }

    void loadImports();
    void loadOrganizations();
  });

  async function loadOrganizations() {
    const isCurrent = orgsLatest.begin();
    orgsError = '';
    organizations = [];
    try {
      const list = await orgs.list();
      if (isCurrent()) organizations = list;
    } catch (e) {
      if (isCurrent()) orgsError = toErrorMessage(e, t('errors.load_failed'));
    }
  }

  async function loadImports() {
    const isCurrent = latest.begin();
    loading = true;
    error = '';
    try {
      const list = await imports.list();
      if (!isCurrent()) return;
      taskList = list;
    } catch (e) {
      if (!isCurrent()) return;
      error = toErrorMessage(e, t('errors.load_failed'));
    } finally {
      if (isCurrent()) {
        loading = false;
      }
    }
  }

  function handleDeleted(id: number) {
    taskList = taskList.filter((task) => task.id !== id);
  }

  function handleRetried(retried: ImportTask) {
    taskList = taskList.map((task) => task.id === retried.id ? retried : task);
  }
</script>

<svelte:head>
  <title>{t('imports.page_title')}</title>
</svelte:head>

<div class="page-container">
  <div class="page-header">
    <div>
      <h1>{t('nav.imports')}</h1>
      <p class="subtitle">{t('imports.subtitle')}</p>
    </div>
    <button class="btn-secondary" type="button" onclick={loadImports} disabled={loading}>{t('imports.refresh')}</button>
  </div>

  {#if error}
    <ErrorBanner message={error} />
  {/if}

  <section class="panel surface">
    <h2>{t('imports.new_title')}</h2>
    {#if orgsError}
      <ErrorBanner message={orgsError} />
    {/if}
    <ImportForm initialOwner={user?.username} {organizations} {preferredOwner} onStarted={loadImports} />
  </section>

  <section class="panel surface">
    <h2>{t('imports.tasks_title')}</h2>
    {#if loading}
      <LoadingState />
    {:else if taskList.length === 0}
      <EmptyState title={t('imports.empty')} />
    {:else}
      <ImportTaskTable tasks={taskList} onDeleted={handleDeleted} onRetried={handleRetried} />
    {/if}
  </section>
</div>

<style>

  h1 {
    margin: 0 0 4px;
  }

  h2 {
    margin: 0 0 16px;
  }

  .panel {
    margin-bottom: 20px;
    padding: 16px;
  }

  button:disabled {
    opacity: 0.6;
    cursor: not-allowed;
  }

  @media (max-width: 720px) {
    .page-header {
      display: block;
    }
  }
</style>
