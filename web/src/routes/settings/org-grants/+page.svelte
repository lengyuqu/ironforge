<script lang="ts">
  import { page } from '$app/state';
  import { request, withApiBase } from '$lib/api/_base.svelte';
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import OrgGrantReview, { type GrantReviewBounds } from '$lib/components/settings/OrgGrantReview.svelte';
  import { createT } from '$lib/i18n';
  import { getUser } from '$lib/stores/auth.svelte';
  import { toErrorMessage } from '$lib/utils/error';

  interface Review {
    id: string;
    organization: string;
    subject: string;
    client_id: string;
    state: 'pending' | 'approved' | 'denied' | 'expired' | 'superseded';
    current: GrantReviewBounds | null;
    requested: GrantReviewBounds;
    review_expires_at: string;
    may_decide: boolean;
  }

  const t = createT();
  const path = $derived.by(() => {
    const org = page.url.searchParams.get('org');
    const id = page.url.searchParams.get('request');
    if (!org || org === '.' || org === '..' || !id || !/^[\da-f]{8}(?:-[\da-f]{4}){3}-[\da-f]{12}$/i.test(id)) return null;
    return `/orgs/${encodeURIComponent(org)}/grants/requests/${encodeURIComponent(id)}`;
  });
  let approval = $state<Review | null>(null);
  let busy = $state(false);
  let error = $state('');
  let refresh = $state(0);

  $effect(() => {
    if (busy || approval?.state !== 'pending') return;
    const remaining = Date.parse(approval.review_expires_at) - Date.now();
    if (!Number.isFinite(remaining)) return;
    // The server owns the decision. If the local clock is ahead, avoid
    // repeatedly fetching a still-pending request with a zero delay.
    const timer = setTimeout(() => { refresh += 1; }, remaining > 0 ? remaining + 50 : 15_000);
    const onVisible = () => {
      if (document.visibilityState === 'visible') refresh += 1;
    };
    document.addEventListener('visibilitychange', onVisible);
    return () => {
      clearTimeout(timer);
      document.removeEventListener('visibilitychange', onVisible);
    };
  });

  $effect(() => {
    const selected = path;
    const username = getUser()?.username;
    void refresh;
    approval = null;
    error = '';
    if (!selected || !username) return;
    const abort = new AbortController();
    request<Review>(selected, { signal: abort.signal, cache: 'no-store' })
      .then(value => { if (!abort.signal.aborted) approval = value; })
      .catch(err => {
        if (!abort.signal.aborted) error = toErrorMessage(err, t('settings.org_grants.load_failed'));
      });
    return () => abort.abort();
  });

  async function decide(approve: boolean) {
    const selected = path;
    if (busy || !selected || approval?.state !== 'pending' || !approval.may_decide) return;
    busy = true;
    error = '';
    try {
      // Consent uses the HttpOnly browser session exclusively.
      const response = await fetch(withApiBase(`${selected}/decision`), {
        method: 'POST',
        credentials: 'same-origin',
        mode: 'same-origin',
        redirect: 'error',
        headers: { 'Content-Type': 'application/json' },
        signal: AbortSignal.timeout(30_000),
        body: JSON.stringify({ approve }),
      });
      const refreshed = response.ok
        ? (await response.json() as Review)
        : await request<Review>(selected, { cache: 'no-store' });
      if (path === selected) {
        approval = refreshed;
        if (!response.ok && refreshed.state === 'pending') error = t('settings.org_grants.decision_failed');
      }
    } catch {
      if (path === selected) error = t('settings.org_grants.decision_failed');
    } finally {
      busy = false;
    }
  }

  function stateMessage(state: Review['state']) {
    switch (state) {
      case 'pending': return t('settings.org_grants.unavailable');
      case 'approved': return t('settings.org_grants.approved');
      case 'denied': return t('settings.org_grants.denied');
      case 'expired': return t('settings.org_grants.expired');
      case 'superseded': return t('settings.org_grants.superseded');
    }
  }
</script>

<svelte:head><title>{t('settings.org_grants.title')} · IronForge</title></svelte:head>

{#if getUser()}
  <section>
    <h1>{t('settings.org_grants.title')}</h1>
    {#if error}<ErrorBanner message={error} />{/if}
    {#if !path}
      <p>{t('settings.org_grants.invalid_link')}</p>
    {:else if approval?.state === 'pending' && approval.may_decide}
      <OrgGrantReview
        organization={approval.organization} subject={approval.subject} client={approval.client_id}
        current={approval.current} requested={approval.requested} requestExpiresAt={approval.review_expires_at}
        {busy} onDecide={decide}
      />
    {:else if approval}
      <p role="status">{stateMessage(approval.state)}</p>
    {:else if !error}
      <p role="status">{t('common.loading')}</p>
    {/if}
  </section>
{/if}

<style>
  section { max-width: 48rem; }
  h1 { margin: 0 0 1.25rem; }
</style>
