<script lang="ts">
  // Labels grid — pure presentation: renders label cards and delegates
  // edit/delete intents to the parent via callbacks.
  import type { Label } from '$lib/types/entities';
  import { createT } from '$lib/i18n';

  const t = createT();

  interface Props {
    items: Label[];
    onEdit?: (label: Label) => void;
    onDelete?: (label: Label) => void;
    issueHref?: (labelId: number, state: 'open' | 'closed' | 'all') => string;
  }

  let { items, onEdit, onDelete, issueHref }: Props = $props();
</script>

<div class="labels-grid">
  {#each items as label (label.id)}
    <div class="label-card surface">
      <div class="label-info">
        <div class="label-color" style:background-color={label.color} aria-hidden="true"></div>
        <div class="label-text">
          {#if issueHref}
            <a class="label-name" href={issueHref(label.id, 'all')}>{label.name}</a>
          {:else}
            <span class="label-name">{label.name}</span>
          {/if}
          {#if label.description}
            <span class="label-desc">{label.description}</span>
          {/if}
        </div>
      </div>
      {#if issueHref}
        <div class="label-counts">
          {#if label.open_issues != null}
            <a href={issueHref(label.id, 'open')}>{t('labels.directory.open_count', { count: label.open_issues })}</a>
          {/if}
          {#if label.closed_issues != null}
            <a href={issueHref(label.id, 'closed')}>{t('labels.directory.closed_count', { count: label.closed_issues })}</a>
          {/if}
        </div>
      {/if}
      {#if onEdit || onDelete}
        <div class="label-actions">
          {#if onEdit}<button class="btn-icon" onclick={() => onEdit?.(label)} title={t('common.edit')}>✏️</button>{/if}
          {#if onDelete}<button class="btn-icon" onclick={() => onDelete?.(label)} title={t('common.delete')}>🗑️</button>{/if}
        </div>
      {/if}
    </div>
  {/each}
</div>

<style>
  .labels-grid {
    display: flex;
    flex-direction: column;
    gap: 0.75rem;
  }

  .label-card {
    display: flex;
    justify-content: space-between;
    align-items: center;
    flex-wrap: wrap;
    gap: 12px;
    padding: 1rem;
    transition: all 0.2s;
  }

  .label-card:hover {
    border-color: var(--accent);
  }

  .label-info {
    display: flex;
    align-items: center;
    gap: 0.75rem;
    min-width: 0;
  }

  .label-color {
    width: 20px;
    height: 20px;
    border-radius: 50%;
    flex-shrink: 0;
  }

  .label-text {
    display: flex;
    flex-direction: column;
    gap: 0.25rem;
    overflow-wrap: anywhere;
  }
  a.label-name { color: var(--accent); }
  .label-counts { display: flex; flex-wrap: wrap; gap: 8px 16px; font-size: 0.85rem; }

  .label-name {
    font-weight: 600;
    color: var(--text-primary);
    font-size: 0.95rem;
  }

  .label-desc {
    color: var(--text-secondary);
    font-size: 0.85rem;
  }

  .label-actions {
    display: flex;
    gap: 0.5rem;
  }

  @media (hover: hover) {
    .label-actions { opacity: 0; transition: opacity 0.2s; }
    .label-card:hover .label-actions, .label-card:focus-within .label-actions { opacity: 1; }
  }
</style>
