<script lang="ts">
  import { toErrorMessage } from '$lib/utils/error';
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import LoadingState from '$lib/components/LoadingState.svelte';
  import { isAuthReady, isLoggedIn, isAdmin } from '$lib/stores/auth.svelte';
  import { goto } from '$app/navigation';
  import { page } from '$app/state';
  import { createT } from '$lib/i18n';
  import { createLatest } from '$lib/utils/latest';
  import { buildQueryHref, readPageParam } from '$lib/utils/urlQuery';
  import { admin, type AdminUser } from '$lib/api/client.svelte';
  import AdminUserTable from '$lib/components/admin/AdminUserTable.svelte';
  import UserEditModal from '$lib/components/admin/UserEditModal.svelte';
  import UserDeleteModal from '$lib/components/admin/UserDeleteModal.svelte';

  const t = createT();
  const latest = createLatest();

  let users = $state<AdminUser[]>([]);
  let currentPage = $derived(readPageParam(page.url));
  let perPage = $state(20);
  let totalPages = $state(1);
  let total = $state(0);
  let loading = $state(true);
  let error = $state('');
  let editTarget = $state<AdminUser | null>(null);
  let deleteTarget = $state<AdminUser | null>(null);

  $effect(() => {
    if (!isAuthReady()) return;
    if (!isLoggedIn()) { goto('/login'); return; }
    if (!isAdmin()) { goto('/dashboard'); return; }
    void loadUsers();
  });

  async function loadUsers() {
    const reqPage = currentPage;
    const reqPerPage = perPage;
    const isCurrent = latest.begin();
    loading = true;
    error = '';
    try {
      const result = await admin.listUsers(reqPage, reqPerPage);
      if (!isCurrent()) return;
      users = result.data;
      total = result.pagination?.total ?? 0;
      totalPages = result.pagination?.total_pages ?? 1;
    } catch (e) {
      if (!isCurrent()) return;
      error = toErrorMessage(e, t('errors.load_failed'));
    } finally {
      if (isCurrent()) {
        loading = false;
      }
    }
  }

  function handlePageChange(next: number) {
    void goto(buildQueryHref(page.url, { page: next <= 1 ? null : next }), { keepFocus: true });
  }
</script>

<svelte:head>
  <title>{t('admin.users.title')} · {t('admin.title')} · IronForge</title>
</svelte:head>

<div class="header">
  <h1>{t('admin.users.title')}</h1>
  <p class="meta">{total} {t('admin.users.total')}</p>
</div>

{#if error}
  <ErrorBanner message={error} />
{/if}

{#if loading}
  <LoadingState />
{:else}
  <AdminUserTable
    users={users}
    page={currentPage}
    totalPages={totalPages}
    onPageChange={handlePageChange}
    onEdit={(u) => (editTarget = u)}
    onDelete={(u) => (deleteTarget = u)}
    onRefresh={loadUsers}
  />
{/if}

{#if editTarget}
  <UserEditModal
    user={editTarget}
    onClose={() => (editTarget = null)}
    onSaved={loadUsers}
  />
{/if}

{#if deleteTarget}
  <UserDeleteModal
    user={deleteTarget}
    onClose={() => (deleteTarget = null)}
    onDeleted={loadUsers}
  />
{/if}

<style>
  .header { margin-bottom: 1.5rem; }
  h1 { margin: 0 0 0.25rem; }
  .meta { color: var(--text-secondary); margin: 0; }
</style>
