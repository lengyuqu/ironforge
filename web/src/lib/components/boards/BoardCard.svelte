<script lang="ts">
  import type { BoardCard as BoardCardType, BoardColumnFull } from '$lib/types/entities';
  import { createT } from '$lib/i18n';

  const t = createT();

  let {
    owner,
    repo,
    card,
    columns = [],
    onMove,
    onDelete,
  }: {
    owner: string;
    repo: string;
    card: BoardCardType;
    columns?: BoardColumnFull[];
    onMove?: (cardId: number, destination: BoardColumnFull) => Promise<void>;
    onDelete: (cardId: number) => void;
  } = $props();

  let moving = $state(false);
  let destinations = $derived(columns.filter(({ column }) => column.id !== card.column_id));

  async function chooseColumn(select: HTMLSelectElement) {
    const destination = destinations.find(({ column }) => column.id === Number(select.value));
    select.selectedIndex = 0;
    if (!destination || !onMove || moving) return;
    moving = true;
    try {
      await onMove(card.id, destination);
    } finally {
      moving = false;
    }
  }

  function handleDragStart(e: DragEvent) {
    // Card id travels with the drag payload; drop targets read it via dataTransfer.
    e.dataTransfer?.setData('text/plain', String(card.id));
    if (e.dataTransfer) e.dataTransfer.effectAllowed = 'move';
  }
</script>

<div
  class="card"
  draggable={!moving}
  ondragstart={handleDragStart}
  role="listitem"
>
  <div class="card-content">
    {#if card.issue}
      <a href={`/${owner}/${repo}/issues/${card.issue.number}`} class="card-issue-link">
        #{card.issue.number}
      </a>
    {/if}
    <span class="card-note">{card.note || card.issue?.title || ''}</span>
    {#if onMove && destinations.length}
      <select
        aria-label={t('board.moveTo') + ' · ' + (card.note || card.issue?.title || '#' + card.id)}
        disabled={moving}
        onchange={(event) => chooseColumn(event.currentTarget)}
      >
        <option value="" disabled selected>{t('board.moveTo')}</option>
        {#each destinations as { column } (column.id)}
          <option value={column.id}>{column.name}</option>
        {/each}
      </select>
    {/if}
  </div>
  <button
    class="card-delete"
    disabled={moving}
    aria-label={t('board.removeCard')}
    onclick={() => onDelete(card.id)}
    title={t('board.removeCard')}
  >✕</button>
</div>

<style>
  .card {
    background: var(--bg-primary); border: 1px solid var(--border);
    border-radius: var(--radius); padding: 10px 10px 10px 12px;
    cursor: grab; transition: border-color 0.15s, box-shadow 0.15s;
    display: flex; align-items: flex-start; justify-content: space-between; gap: 8px;
  }
  .card:hover { border-color: var(--text-muted); box-shadow: 0 1px 4px rgba(0,0,0,0.15); }
  .card-content { flex: 1; min-width: 0; }
  .card-issue-link {
    font-size: 11px; color: var(--accent); text-decoration: none; font-weight: 600;
    display: block; margin-bottom: 2px;
  }
  .card-note { font-size: 13px; color: var(--text-primary); word-break: break-word; }
  select {
    display: block; margin-top: 6px; max-width: 100%; width: fit-content;
    background: var(--bg-primary); color: var(--text-secondary); cursor: pointer;
    border: 1px solid var(--border); border-radius: var(--radius);
    font-size: 12px; padding: 3px 6px;
  }
  .card-delete {
    flex: 0 0 auto; background: none; border: none; color: var(--text-muted);
    font-size: 12px; cursor: pointer; padding: 0; line-height: 1;
    opacity: 0; transition: opacity 0.1s;
  }
  .card:hover .card-delete, .card:focus-within .card-delete { opacity: 1; }
  @media (hover: none), (pointer: coarse) {
    .card-delete { opacity: 1; min-width: 32px; min-height: 32px; }
    select { min-height: 36px; }
  }
  .card-delete:hover { color: var(--red); }
</style>
