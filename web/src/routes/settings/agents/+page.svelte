<script lang="ts">
  import { toErrorMessage } from '$lib/utils/error';
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import { goto } from '$app/navigation';
  import { agents, type AgentInfo } from '$lib/api/client.svelte';
  import { isAuthReady, isLoggedIn } from '$lib/stores/auth.svelte';
  import AgentCreateForm from '$lib/components/settings/AgentCreateForm.svelte';
  import AgentList from '$lib/components/settings/AgentList.svelte';
  import AgentTokenPanel from '$lib/components/settings/AgentTokenPanel.svelte';
  import { createT } from '$lib/i18n';
  import { createLatest } from '$lib/utils/latest';

  const t = createT();
  const latest = createLatest();

  let agentList = $state<AgentInfo[]>([]);
  let loading = $state(true);
  let error = $state('');
  let tokenAgent = $state<AgentInfo | null>(null);

  $effect(() => {
    if (!isAuthReady()) return;
    if (!isLoggedIn()) {
      goto('/login');
      return;
    }
    void loadAgents();
  });

  async function loadAgents() {
    const isCurrent = latest.begin();
    try {
      loading = true;
      error = '';
      const list = await agents.list();
      if (!isCurrent()) return;
      agentList = list;
    } catch (err) {
      if (!isCurrent()) return;
      error = toErrorMessage(err, t('settings.agents.load_failed'));
    } finally {
      if (isCurrent()) {
        loading = false;
      }
    }
  }
</script>

<svelte:head>
  <title>{t('settings.agents.title')} · IronForge</title>
</svelte:head>

<div class="agents-page">
  <header class="page-header">
    <div>
      <h1>{t('settings.agents.title')}</h1>
      <p>{t('settings.agents.subtitle')}</p>
    </div>
  </header>

  {#if error}
    <ErrorBanner message={error} />
  {/if}

  <AgentCreateForm onCreated={loadAgents} />

  <AgentList
    {agentList}
    {loading}
    onRefresh={loadAgents}
    onManageTokens={(agent) => (tokenAgent = agent)}
  />
</div>

{#if tokenAgent}
  <AgentTokenPanel agent={tokenAgent} onClose={() => (tokenAgent = null)} />
{/if}

<style>
  .agents-page {
    max-width: 980px;
  }

  h1 {
    margin: 0 0 6px;
  }

  p {
    margin: 0;
    color: var(--text-secondary);
  }
</style>