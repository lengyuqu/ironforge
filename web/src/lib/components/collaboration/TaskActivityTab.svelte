<script lang="ts">
  import type { CollabHandoff, CollabMessage } from '$lib/api/collaboration';
  import Button from '$lib/components/Button.svelte';
  import SectionCard from '$lib/components/collaboration/SectionCard.svelte';
  import StatusBadge from '$lib/components/collaboration/StatusBadge.svelte';
  import { createT } from '$lib/i18n';
  import { KNOWN, formatTime, shortId } from '$lib/utils/collaboration';

  interface Props {
    sessionLabel: (id: string | null) => string;
    handoffs: CollabHandoff[];
    handoffsCursor: string | null;
    handoffsLoading: boolean;
    handoffsError: string;
    messages: CollabMessage[];
    messagesMore: boolean;
    messagesLoading: boolean;
    messagesError: string;
    onLoadMoreHandoffs: () => void;
    onLoadMoreMessages: () => void;
  }

  let {
    sessionLabel,
    handoffs,
    handoffsCursor,
    handoffsLoading,
    handoffsError,
    messages,
    messagesMore,
    messagesLoading,
    messagesError,
    onLoadMoreHandoffs,
    onLoadMoreMessages,
  }: Props = $props();

  const t = createT();
</script>

<SectionCard
  title={t('collab.handoffs.title')}
  note={t('collab.handoffs.note')}
  loading={handoffsLoading && handoffs.length === 0}
  error={handoffsError}
  count={handoffs.length}
>
  {#if handoffs.length === 0}
    <p class="muted">{t('collab.none')}</p>
  {:else}
    <ul class="list">
      {#each handoffs as h (h.id)}
        <li>
          <div class="row">
            <span class="grow text">{sessionLabel(h.from_session_id)} → {sessionLabel(h.to_session_id)}</span>
            <StatusBadge value={h.status} prefix="collab.handoff_status" known={KNOWN.handoffStatus} good={['accepted']} warn={['pending']} />
            <span class="when">{formatTime(h.created_at)}</span>
          </div>
          <div class="body">{h.summary}</div>
          {#if h.completed}<p class="sec"><strong>{t('collab.handoffs.completed')}</strong></p><div class="body">{h.completed}</div>{/if}
          {#if h.next_steps}<p class="sec"><strong>{t('collab.handoffs.next_steps')}</strong></p><div class="body">{h.next_steps}</div>{/if}
          {#if h.blockers}<p class="sec"><strong>{t('collab.handoffs.blockers')}</strong></p><div class="body">{h.blockers}</div>{/if}
          {#if h.commit_sha}<p class="muted">commit <code>{shortId(h.commit_sha)}</code></p>{/if}
        </li>
      {/each}
    </ul>
  {/if}
  {#if handoffsCursor}
    <Button size="sm" disabled={handoffsLoading} onclick={onLoadMoreHandoffs}>{t('collab.load_more')}</Button>
  {/if}
</SectionCard>

<SectionCard
  title={t('collab.messages.title')}
  note={t('collab.messages.note')}
  loading={messagesLoading && messages.length === 0}
  error={messagesError}
  count={messages.length}
>
  {#if messages.length === 0}
    <p class="muted">{t('collab.none')}</p>
  {:else}
    <ol class="timeline">
      {#each messages as m (m.id)}
        <li>
          <div class="row">
            <span class="muted">#{m.seq}</span>
            <StatusBadge value={m.kind} prefix="collab.message_kind" known={KNOWN.messageKind} warn={['help']} bad={['blocker']} />
            <span class="text">{sessionLabel(m.author_session_id)}</span>
            <span class="when">{formatTime(m.created_at)}</span>
          </div>
          <div class="body">{m.body}</div>
          {#if m.commit_sha}<p class="muted">commit <code>{shortId(m.commit_sha)}</code></p>{/if}
        </li>
      {/each}
    </ol>
  {/if}
  {#if messagesMore}
    <Button size="sm" disabled={messagesLoading} onclick={onLoadMoreMessages}>{t('collab.load_more')}</Button>
  {/if}
</SectionCard>

<style>
  .muted { color: var(--text-muted); font-size: 12px; margin: 2px 0; }
  .text { overflow-wrap: anywhere; min-width: 0; }
  .when { color: var(--text-muted); font-size: 12px; white-space: nowrap; }
  .grow { flex: 1 1 200px; min-width: 0; }
  .row { display: flex; align-items: center; gap: 8px; flex-wrap: wrap; }
  .list { list-style: none; margin: 0 0 8px; padding: 0; }
  .list > li { padding: 8px 0; border-top: 1px solid var(--border-light); }
  .list > li:first-child { border-top: none; }
  .body { white-space: pre-wrap; overflow-wrap: anywhere; margin: 6px 0; font-size: 14px; }
  .sec { margin: 6px 0 0; font-size: 12px; }
  .timeline { list-style: none; margin: 0 0 8px; padding: 0; }
  .timeline > li { padding: 8px 0 8px 12px; border-left: 2px solid var(--border); margin-left: 4px; }
  code { font-family: var(--font-mono); font-size: 12px; }
</style>
