<script lang="ts">
  import { onDestroy, untrack } from 'svelte';
  import FormField from '$lib/components/FormField.svelte';
  import { webhooks } from '$lib/api/client.svelte';
  import { WEBHOOK_CHANNELS, type RepositoryWebhook, type WebhookChannel } from '$lib/api/webhooks';
  import { toast } from '$lib/components/toast.svelte';
  import { toErrorMessage } from '$lib/utils/error';
  import { createT } from '$lib/i18n';

  const t = createT();
  const formId = $props.id();

  let {
    owner,
    repo,
    hook,
    onCreated,
    onCancel,
  }: {
    owner: string;
    repo: string;
    hook?: RepositoryWebhook;
    onCreated: () => void | Promise<void>;
    onCancel?: () => void;
  } = $props();

  const eventOptions = [
    'push',
    'issue.opened',
    'issue.closed',
    'issue.comment',
    'pull_request.opened',
    'pull_request.closed',
    'pull_request.merged',
    'release.created',
    'release.deleted',
    'branch.created',
    'branch.deleted',
    'tag.created',
    'tag.deleted',
    'milestone.closed',
    // Declared by agent clients; the receiver gets ids, titles and a link, not bodies.
    'collab.question.asked',
    'collab.task.blocked',
  ];

  const initial = untrack(() => hook);
  const originalChannel = initial?.channel ?? 'ironforge';
  let channel = $state<WebhookChannel>(originalChannel);
  let url = $state('');
  let chatId = $state('');
  let topicId = $state('');
  let botToken = $state('');
  let roomId = $state('');
  let packagistUser = $state('');
  let packagistToken = $state('');
  let repositoryUrl = $state('');
  let secret = $state('');
  let clearSecret = $state(false);
  let contentType = $state<'json' | 'form'>(initial?.content_type === 'form' ? 'form' : 'json');
  let active = $state(initial?.active ?? true);
  let selectedEvents = $state<string[]>(initial?.events.split(',').map((event) => event.trim()).filter(Boolean) ?? ['push']);
  let saving = $state(false);
  let mounted = true;
  const generic = $derived(channel === 'ironforge' || channel === 'gitea' || channel === 'gogs');
  const usesSecret = $derived(generic || channel === 'dingtalk' || channel === 'feishu' || channel === 'matrix');
  const targetStarted = $derived(Boolean(url.trim() || botToken.trim() || chatId.trim() || topicId.trim()
    || roomId.trim() || packagistUser.trim() || packagistToken.trim() || repositoryUrl.trim()));
  const needsTarget = $derived(!initial || channel !== originalChannel || targetStarted);
  const targetComplete = $derived(Boolean(
    channel === 'telegram' ? botToken.trim() && chatId.trim()
      : channel === 'packagist' ? packagistUser.trim() && packagistToken.trim() && repositoryUrl.trim()
      : channel === 'matrix' ? url.trim() && roomId.trim() && secret.trim()
      : url.trim(),
  ));
  const visibleEvents = $derived([...new Set([...eventOptions, ...selectedEvents.filter((event) => event !== '*')])]);

  onDestroy(() => { mounted = false; });

  function resetTarget() {
    url = '';
    chatId = '';
    topicId = '';
    botToken = '';
    roomId = '';
    packagistUser = '';
    packagistToken = '';
    repositoryUrl = '';
    secret = '';
    clearSecret = false;
  }

  function selectChannel(next: WebhookChannel) {
    channel = next;
    resetTarget();
    contentType = next === originalChannel && initial?.content_type === 'form' ? 'form' : 'json';
    if (next === 'packagist') selectedEvents = ['push'];
  }

  function buildTarget(): string {
    if (channel === 'telegram') {
      const token = botToken.trim();
      if (!/^\d+:[A-Za-z0-9_-]+$/.test(token)) throw new Error(t('settings.webhooks.invalid_bot_token'));
      const endpoint = new URL(`https://api.telegram.org/bot${token}/sendMessage`);
      endpoint.searchParams.set('chat_id', chatId.trim());
      if (topicId.trim()) endpoint.searchParams.set('message_thread_id', topicId.trim());
      return endpoint.href;
    }
    if (channel === 'packagist') {
      const endpoint = new URL('https://packagist.org/api/update-package');
      endpoint.searchParams.set('username', packagistUser.trim());
      endpoint.searchParams.set('apiToken', packagistToken.trim());
      endpoint.searchParams.set('repository_url', repositoryUrl.trim());
      return endpoint.href;
    }
    if (channel === 'matrix') {
      let endpoint: URL;
      try { endpoint = new URL(url.trim()); }
      catch { throw new Error(t('settings.webhooks.invalid_target')); }
      endpoint.pathname = `${endpoint.pathname.replace(/\/$/, '')}/_matrix/client/v3/rooms/${encodeURIComponent(roomId.trim())}/send/m.room.message`;
      endpoint.search = '';
      endpoint.hash = '';
      return endpoint.href;
    }
    return url.trim();
  }

  function toggleEvent(event: string, checked: boolean) {
    selectedEvents = checked
      ? Array.from(new Set([...selectedEvents, event]))
      : selectedEvents.filter((item) => item !== event);
  }

  async function saveWebhook(event: SubmitEvent) {
    event.preventDefault();
    if (saving) return;
    if (needsTarget && !targetComplete) {
      toast.error(channel === 'telegram' || channel === 'matrix' || channel === 'packagist'
        ? t('settings.webhooks.destination_required') : t('settings.webhooks.url_required', 'Enter a payload URL.'));
      return;
    }
    if (selectedEvents.length === 0) {
      toast.error(t('settings.webhooks.events_required', 'Select at least one event.'));
      return;
    }

    saving = true;
    try {
      const target = needsTarget ? buildTarget() : undefined;
      const payload = {
        channel,
        content_type: generic ? contentType : 'json' as const,
        secret: usesSecret ? (clearSecret ? '' : secret.trim() || undefined) : undefined,
        active,
        events: selectedEvents,
      };
      if (initial) {
        await webhooks.update(owner, repo, initial.id, { ...payload, url: target });
      } else if (target) {
        await webhooks.create(owner, repo, { ...payload, url: target });
      }
      if (mounted) {
        if (!initial) {
          selectChannel('ironforge');
          active = true;
          selectedEvents = ['push'];
        }
        toast.success(initial ? t('settings.webhooks.updated', 'Webhook updated.') : t('settings.webhooks.created', 'Webhook created.'));
        await onCreated();
      }
    } catch (e) {
      if (mounted) toast.error(toErrorMessage(e, initial ? t('settings.webhooks.update_failed', 'Failed to update webhook') : t('settings.webhooks.create_failed', 'Failed to create webhook')));
    } finally {
      if (mounted) saving = false;
    }
  }
</script>

<form class="webhook-form" onsubmit={saveWebhook}>
  <FormField id={formId + '-channel'} label={t('settings.webhooks.channel')}>
    {#snippet children()}
      <select id={formId + '-channel'} value={channel} onchange={(event) => selectChannel(event.currentTarget.value as WebhookChannel)} disabled={saving}>
        {#each WEBHOOK_CHANNELS as option}
          <option value={option}>{t(`settings.webhooks.channels.${option}`)}</option>
        {/each}
      </select>
    {/snippet}
  </FormField>
  {#if initial}<p class="target-hint">{t('settings.webhooks.keep_target', { host: initial.url })}</p>{/if}

  {#if channel === 'telegram'}
    <div class="form-row">
      <FormField id={formId + '-bot-token'} label={t('settings.webhooks.bot_token')}>
        {#snippet children()}<input id={formId + '-bot-token'} type="password" bind:value={botToken} autocomplete="new-password" disabled={saving} />{/snippet}
      </FormField>
      <FormField id={formId + '-chat-id'} label={t('settings.webhooks.chat_id')}>
        {#snippet children()}<input id={formId + '-chat-id'} bind:value={chatId} disabled={saving} />{/snippet}
      </FormField>
    </div>
    <FormField id={formId + '-topic-id'} label={t('settings.webhooks.topic_id')}>
      {#snippet children()}<input id={formId + '-topic-id'} inputmode="numeric" bind:value={topicId} disabled={saving} />{/snippet}
    </FormField>
  {:else if channel === 'packagist'}
    <div class="form-row">
      <FormField id={formId + '-packagist-user'} label={t('settings.webhooks.packagist_user')}>
        {#snippet children()}<input id={formId + '-packagist-user'} bind:value={packagistUser} autocomplete="off" disabled={saving} />{/snippet}
      </FormField>
      <FormField id={formId + '-packagist-token'} label={t('settings.webhooks.packagist_token')}>
        {#snippet children()}<input id={formId + '-packagist-token'} type="password" bind:value={packagistToken} autocomplete="new-password" disabled={saving} />{/snippet}
      </FormField>
    </div>
    <FormField id={formId + '-source-repo'} label={t('settings.webhooks.repository_url')}>
      {#snippet children()}<input id={formId + '-source-repo'} type="url" bind:value={repositoryUrl} disabled={saving} />{/snippet}
    </FormField>
  {:else}
    <FormField id={formId + '-url'} label={channel === 'matrix' ? t('settings.webhooks.homeserver') : t('settings.webhooks.url', 'Payload URL')}>
      {#snippet children()}
        <input id={formId + '-url'} type="url" bind:value={url} placeholder="https://example.com/webhook" disabled={saving} />
      {/snippet}
    </FormField>
    {#if channel === 'matrix'}
      <FormField id={formId + '-room-id'} label={t('settings.webhooks.room_id')}>
        {#snippet children()}<input id={formId + '-room-id'} bind:value={roomId} disabled={saving} />{/snippet}
      </FormField>
    {/if}
  {/if}

  {#if generic || usesSecret}
  <div class="form-row">
    {#if generic}
    <FormField id={formId + '-content-type'} label={t('settings.webhooks.content_type', 'Content type')}>
      {#snippet children()}
        <select id={formId + '-content-type'} bind:value={contentType} disabled={saving}>
          <option value="json">application/json</option>
          <option value="form">application/x-www-form-urlencoded</option>
        </select>
      {/snippet}
    </FormField>
    {/if}

    {#if usesSecret}
    <FormField id={formId + '-secret'} label={channel === 'matrix' ? t('settings.webhooks.access_token') : t('settings.webhooks.secret', 'Secret')}>
      {#snippet children()}
        <input id={formId + '-secret'} type="password" bind:value={secret} autocomplete="new-password" disabled={saving || clearSecret} />
      {/snippet}
    </FormField>
    {/if}
  </div>
  {/if}
  {#if initial?.has_secret && usesSecret && channel === originalChannel && channel !== 'matrix'}
    <label class="checkbox-row">
      <input type="checkbox" bind:checked={clearSecret} disabled={saving || Boolean(secret)} />
      <span>{t('settings.webhooks.clear_secret')}</span>
    </label>
  {/if}

  {#if channel === 'packagist'}
    <p class="target-hint">{t('settings.webhooks.push_only')}</p>
  {:else}
    <label class="checkbox-row">
      <input type="checkbox" checked={selectedEvents.includes('*')} disabled={saving}
        onchange={(event) => (selectedEvents = event.currentTarget.checked ? ['*'] : ['push'])} />
      <span>{t('settings.webhooks.all_events')}</span>
    </label>
    {#if !selectedEvents.includes('*')}
  <fieldset class="event-grid">
    <legend>{t('settings.webhooks.events', 'Events')}</legend>
    {#each visibleEvents as event (event)}
      <label>
        <input
          type="checkbox"
          checked={selectedEvents.includes(event)}
          disabled={saving}
          onchange={(e) => toggleEvent(event, e.currentTarget.checked)}
        />
        <span>{event}</span>
      </label>
    {/each}
  </fieldset>
    {/if}
  {/if}

  <label class="checkbox-row">
    <input type="checkbox" bind:checked={active} disabled={saving} />
    <span>{t('settings.webhooks.active', 'Active')}</span>
  </label>

  <div class="actions">
    <button class="btn btn-primary" type="submit" disabled={saving || (needsTarget && !targetComplete) || selectedEvents.length === 0}>
      {saving ? t('common.loading') : initial ? t('common.save') : t('settings.webhooks.create', 'Add webhook')}
    </button>
    {#if onCancel}<button class="btn btn-outline" type="button" onclick={onCancel} disabled={saving}>{t('common.cancel')}</button>{/if}
  </div>
</form>

<style>
  .webhook-form {
    display: flex;
    flex-direction: column;
    gap: 1rem;
  }

  .target-hint { margin: 0; color: var(--text-secondary); font-size: 0.85rem; overflow-wrap: anywhere; }

  .form-row {
    display: grid;
    grid-template-columns: minmax(0, 1fr) minmax(0, 1fr);
    gap: 1rem;
  }

  label,
  legend {
    color: var(--text-primary);
    font-size: 0.9rem;
    font-weight: 500;
  }

  .event-grid {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(150px, 1fr));
    gap: 0.75rem;
    margin: 0;
    padding: 1rem;
    border: 1px solid var(--border);
    border-radius: 6px;
  }

  .event-grid label,
  .checkbox-row {
    display: flex;
    align-items: center;
    gap: 0.5rem;
    color: var(--text-primary);
    font-weight: 400;
  }

  .actions {
    display: flex;
    gap: 0.75rem;
  }

  @media (max-width: 720px) {
    .form-row {
      display: flex;
      flex-direction: column;
      align-items: stretch;
    }
  }
</style>
