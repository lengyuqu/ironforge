<script lang="ts">
  import { createT } from '$lib/i18n';
  import { confirmDialog } from '$lib/components/confirm.svelte';
  import { boards } from '$lib/api/client.svelte';
  import { toast } from '$lib/components/toast.svelte';
  import { toErrorMessage } from '$lib/utils/error';
  import type { BoardCard as BoardCardType, BoardColumn as BoardColumnType, BoardColumnFull } from '$lib/types/entities';
  import BoardCard from './BoardCard.svelte';


  const t = createT();
  let {
    owner,
    repo,
    boardId,
    column,
    cards,
    columns = [],
    onRefresh,
  }: {
    owner: string;
    repo: string;
    boardId: number;
    column: BoardColumnType;
    cards: BoardCardType[];
    columns?: BoardColumnFull[];
    onRefresh: () => void | Promise<void>;
  } = $props();

  // Local drag highlight + add-card form state (was page-level Record keyed by column id)
  let dragOver = $state(false);
  let showAddCard = $state(false);
  let newCardNote = $state('');
  let adding = $state(false);

  function onDragOver(e: DragEvent) {
    e.preventDefault();
    if (e.dataTransfer) e.dataTransfer.dropEffect = 'move';
    dragOver = true;
  }

  function onDragLeave(e: DragEvent) {
    const rel = e.relatedTarget as Element | null;
    if (!rel || !(e.currentTarget as Element).contains(rel)) {
      dragOver = false;
    }
  }

  async function onDrop(e: DragEvent) {
    e.preventDefault();
    dragOver = false;
    const raw = e.dataTransfer?.getData('text/plain');
    const cardId = raw ? Number(raw) : NaN;
    if (!cardId || Number.isNaN(cardId)) return;

    // Keyed columns survive refreshes. Only current membership matters
    // when a previously moved card returns to its old column.
    if (cards.some((c) => c.id === cardId)) return;

    await moveCard(cardId, { column, cards });
  }

  async function moveCard(cardId: number, destination: BoardColumnFull) {
    try {
      await boards.moveCard(owner, repo, boardId, cardId, {
        column_id: destination.column.id,
        position: destination.cards.length,
      });
      await onRefresh();
    } catch (err) {
      toast.error(toErrorMessage(err, t('board.moveFailed')));
    }
  }

  async function handleAddCard() {
    const note = newCardNote.trim();
    if (!note || adding) return;
    adding = true;
    try {
      await boards.createCard(owner, repo, boardId, column.id, { note });
      newCardNote = '';
      showAddCard = false;
      await onRefresh();
    } catch (err) {
      toast.error(toErrorMessage(err, t('board.addCardFailed')));
    } finally {
      adding = false;
    }
  }

  async function handleDeleteCard(cardId: number) {
    if (!(await confirmDialog({ variant: 'danger', message: t('board.confirmRemoveCard') }))) return;
    try {
      await boards.deleteCard(owner, repo, boardId, cardId);
      await onRefresh();
    } catch (err) {
      toast.error(toErrorMessage(err, t('board.deleteCardFailed')));
    }
  }

  async function handleDeleteColumn() {
    if (!(await confirmDialog({ variant: 'danger', message: t('confirm.column_delete') }))) return;
    try {
      await boards.deleteColumn(owner, repo, boardId, column.id);
      await onRefresh();
    } catch (err) {
      toast.error(toErrorMessage(err, t('board.deleteColumnFailed')));
    }
  }
</script>

<div
  class="board-column surface"
  class:drag-over={dragOver}
  ondragover={onDragOver}
  ondragleave={onDragLeave}
  ondrop={onDrop}
  role="list"
  aria-label={column.name}
>
  <div class="column-header" style="border-top: 3px solid {column.color || 'var(--accent)'}">
    <span class="column-name">{column.name}</span>
    <div class="column-actions">
      <span class="card-count">{cards.length}</span>
      <button class="btn-ghost btn-xs" onclick={handleDeleteColumn} title={t('board.deleteColumn')}>✕</button>
    </div>
  </div>

  <div class="column-body">
    {#each cards as card (card.id)}
      <BoardCard
        {owner}
        {repo}
        {card}
        {columns}
        onMove={moveCard}
        onDelete={handleDeleteCard}
      />
    {/each}

    {#if showAddCard}
      <div class="add-card-form">
        <textarea
          class="card-textarea"
          rows="2"
          placeholder={t('board.notePlaceholder')}
          disabled={adding}
          bind:value={newCardNote}
          onkeydown={(e) => { if (e.key === 'Enter' && !e.shiftKey && !e.isComposing) { e.preventDefault(); handleAddCard(); } }}
        ></textarea>
        <div class="add-card-actions">
          <button class="btn-primary btn-xs" disabled={adding || !newCardNote.trim()} onclick={handleAddCard}>{t('common.add')}</button>
          <button class="btn-ghost btn-xs" disabled={adding} onclick={() => showAddCard = false}>{t('common.cancel')}</button>
        </div>
      </div>
    {:else}
      <button class="add-card-btn" onclick={() => showAddCard = true}>
        + {t('board.addCard')}
      </button>
    {/if}
  </div>
</div>

<style>
  .board-column {
    flex: 0 0 280px;
    display: flex;
    flex-direction: column;
    min-height: 200px;
    transition: background 0.15s;
  }
  .board-column.drag-over { background: var(--bg-hover); border-color: var(--accent); }

  .column-header {
    display: flex; align-items: center; justify-content: space-between;
    padding: 10px 12px; border-bottom: 1px solid var(--border);
  }
  .column-name { font-size: 13px; font-weight: 600; }
  .column-actions { display: flex; align-items: center; gap: 4px; }
  .card-count {
    background: var(--bg-tertiary); color: var(--text-muted);
    border-radius: 10px; font-size: 11px; font-weight: 600; padding: 1px 7px;
  }

  .column-body { padding: 8px; flex: 1; display: flex; flex-direction: column; gap: 8px; }

  .add-card-btn {
    display: block; width: 100%; padding: 7px; background: none; border: none;
    color: var(--text-muted); font-size: 13px; text-align: left; cursor: pointer;
    border-radius: var(--radius);
  }
  .add-card-btn:hover { background: var(--bg-hover); color: var(--text-primary); }

  .add-card-form { display: flex; flex-direction: column; gap: 6px; }
  .card-textarea {
    width: 100%; padding: 8px; border: 1px solid var(--border);
    border-radius: var(--radius); background: var(--bg-primary);
    color: var(--text-primary); font-size: 13px; resize: none; box-sizing: border-box;
  }
  .add-card-actions { display: flex; gap: 6px; }
</style>
