<script lang="ts">
  import { goto } from '$app/navigation';
  import { page } from '$app/state';
  import { notifications, type NotificationChannel, type NotificationPreferences, type NotificationPreferenceUpdate } from '$lib/api/notifications';
  import { repos } from '$lib/api/repos';
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import LoadingState from '$lib/components/LoadingState.svelte';
  import SuccessBanner from '$lib/components/SuccessBanner.svelte';
  import { createT } from '$lib/i18n';
  import { getUser } from '$lib/stores/auth.svelte';
  import { toErrorMessage } from '$lib/utils/error';
  import { createLatest } from '$lib/utils/latest';
  import { useUnsavedChangesGuard } from '$lib/utils/unsavedChanges.svelte';
  import { buildQueryHref } from '$lib/utils/urlQuery';

  type Choice = 'on' | 'off' | 'inherit';
  const channels = ['in_app', 'email'] as const;
  const latest = createLatest();
  const t = createT();

  const scope = $derived(page.url.searchParams.get('repository') ?? '');
  let repositoryInput = $derived(scope);
  let repoId = $state<number | null>(null);
  let response = $state<NotificationPreferences | null>(null);
  let changes = $state<Record<string, NotificationPreferenceUpdate>>({});
  let loading = $state(true);
  let saving = $state(false);
  let error = $state('');
  let saved = $state(false);
  let scopeVersion = 0;

  const changesList = $derived(Object.values(changes));
  useUnsavedChangesGuard(() => changesList.length > 0);

  const globalPreferences = $derived(new Map(response?.preferences.filter((row) => row.repo_id === null)
    .map((row) => [key(row.event_type, row.channel), row])));
  const overrides = $derived(new Map(response?.preferences.filter((row) => repoId !== null && row.repo_id === repoId)
    .map((row) => [key(row.event_type, row.channel), row])));
  const eventTypes = $derived([...new Set([...globalPreferences.values(), ...overrides.values()].map((row) => row.event_type))]);

  $effect(() => {
    const userId = getUser()?.id;
    changes = {};
    response = null;
    repoId = null;
    saving = false;
    saved = false;
    if (userId) void load(scope);
    return () => {
      scopeVersion += 1;
      latest.invalidate();
    };
  });

  function parseRepository(value: string) {
    const parts = value.trim().split('/');
    if (parts.length !== 2 || parts.some((part) => !part.trim() || /^\.{1,2}$/.test(part.trim()))) return null;
    return parts.map((part) => part.trim());
  }

  async function load(repository: string) {
    const isCurrent = latest.begin();
    const parts = repository ? parseRepository(repository) : null;
    loading = true;
    error = '';
    try {
      if (repository && !parts) {
        error = t('notifications.preferences.invalid_repository');
        return;
      }
      const options = { signal: isCurrent.signal };
      const [preferences, info] = await Promise.all([
        notifications.preferences(options),
        parts ? repos.get(encodeURIComponent(parts[0]), encodeURIComponent(parts[1]), options) : Promise.resolve(null),
      ]);
      if (!isCurrent()) return;
      repoId = info?.id ?? null;
      response = preferences;
    } catch (e) {
      if (isCurrent()) error = toErrorMessage(e, t('errors.load_failed'));
    } finally {
      if (isCurrent()) loading = false;
    }
  }

  function selectRepository(event: SubmitEvent) {
    event.preventDefault();
    const parts = parseRepository(repositoryInput);
    if (!parts) {
      error = t('notifications.preferences.invalid_repository');
      return;
    }
    const repository = parts.join('/');
    if (scope === repository) {
      if (!response && !loading) void load(repository);
      return;
    }
    void goto(buildQueryHref(page.url, { repository }), { keepFocus: true });
  }

  function key(eventType: string, channel: NotificationChannel) {
    return JSON.stringify([eventType, channel]);
  }

  function globalEnabled(eventType: string, channel: NotificationChannel): boolean {
    return globalPreferences.get(key(eventType, channel))?.enabled ?? response?.default_enabled ?? true;
  }

  function storedChoice(eventType: string, channel: NotificationChannel): Choice {
    if (repoId === null) return globalEnabled(eventType, channel) ? 'on' : 'off';
    const override = overrides.get(key(eventType, channel));
    if (!override?.explicit) return 'inherit';
    return override.enabled ? 'on' : 'off';
  }

  function change(eventType: string, channel: NotificationChannel, value: string) {
    const entry = key(eventType, channel);
    if (value === storedChoice(eventType, channel)) delete changes[entry];
    else if (value === 'on' || value === 'off') {
      changes[entry] = { repo_id: repoId, event_type: eventType, channel, enabled: value === 'on' };
    }
    saved = false;
  }

  async function save(event: SubmitEvent) {
    event.preventDefault();
    if (saving || !changesList.length) return;
    const version = scopeVersion;
    saving = true;
    error = '';
    saved = false;
    try {
      const updated = await notifications.savePreferences(changesList);
      if (version !== scopeVersion) return;
      changes = {};
      response = updated;
      saved = true;
    } catch (e) {
      if (version === scopeVersion) error = toErrorMessage(e, t('notifications.preferences.save_failed'));
    } finally {
      if (version === scopeVersion) saving = false;
    }
  }
</script>

<svelte:head>
  <title>{t('notifications.preferences.title')} · IronForge</title>
</svelte:head>

<h1>{t('notifications.preferences.title')}</h1>
<form class="scope-form" onsubmit={selectRepository}>
  <label for="preference-repository">{t('notifications.preferences.repository')}</label>
  <div class="scope-actions">
    <input id="preference-repository" bind:value={repositoryInput} disabled={saving} placeholder="owner/repository" />
    <button type="submit" class="btn-outline" disabled={saving || !repositoryInput.trim()}>{t('notifications.preferences.open_repository')}</button>
  </div>
</form>

{#if error}
  <ErrorBanner message={error}>
    {#if !response && !loading}<button type="button" class="btn btn-sm" onclick={() => load(scope)}>{t('common.retry')}</button>{/if}
  </ErrorBanner>
{/if}
{#if saved}<SuccessBanner message={t('notifications.preferences.saved')} />{/if}

{#if loading}
  <LoadingState />
{:else if response}
  <div class="scope-heading">
    <h2>{scope || t('notifications.preferences.global')}</h2>
    {#if scope}<a href="/settings/notifications">{t('notifications.preferences.global')}</a>{/if}
  </div>
  <form onsubmit={save}>
    <div class="preferences-table gh-card">
      <table>
        <thead>
          <tr>
            <th scope="col">{t('notifications.preferences.event')}</th>
            <th scope="col">{t('notifications.preferences.channels.in_app')}</th>
            <th scope="col">{t('notifications.preferences.channels.email')}</th>
          </tr>
        </thead>
        <tbody>
          {#each eventTypes as eventType (eventType)}
            {@const label = t(`notifications.preferences.events.${eventType}`, eventType)}
            <tr>
              <th scope="row">{label}</th>
              {#each channels as channel}
                {@const stored = storedChoice(eventType, channel)}
                {@const pending = changes[key(eventType, channel)]}
                <td>
                  <select aria-label={`${label} · ${t(`notifications.preferences.channels.${channel}`)}`}
                    value={pending ? pending.enabled ? 'on' : 'off' : stored} disabled={saving}
                    onchange={(event) => change(eventType, channel, event.currentTarget.value)}>
                    {#if stored === 'inherit'}
                      <option value="inherit">{globalEnabled(eventType, channel)
                        ? t('notifications.preferences.inherit_on') : t('notifications.preferences.inherit_off')}</option>
                    {/if}
                    <option value="on">{t('notifications.preferences.on')}</option>
                    <option value="off">{t('notifications.preferences.off')}</option>
                  </select>
                </td>
              {/each}
            </tr>
          {/each}
        </tbody>
      </table>
    </div>
    <button type="submit" class="btn-primary save" disabled={saving || !changesList.length}>
      {saving ? t('common.saving') : t('common.save')}
    </button>
  </form>
{/if}

<style>
  .scope-form { display: grid; gap: 6px; margin-bottom: 16px; }
  .scope-actions, .scope-heading { display: flex; flex-wrap: wrap; gap: 8px; align-items: center; }
  .scope-actions input { flex: 1; min-width: 11rem; max-width: 25rem; }
  .scope-heading { justify-content: space-between; margin-bottom: 8px; overflow-wrap: anywhere; }
  h2 { margin: 0; font-size: 16px; }
  .preferences-table { overflow-x: auto; }
  table { width: 100%; border-collapse: collapse; }
  th, td { padding: 8px 12px; text-align: start; }
  tbody tr { border-top: 1px solid var(--border); }
  tbody th { font-weight: normal; }
  select { width: 100%; min-width: 5rem; }
  .save { margin-top: 12px; }
</style>
