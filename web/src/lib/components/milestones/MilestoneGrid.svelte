<script lang="ts">
  // Milestones grid — pure presentation: renders milestone cards and
  // delegates edit/delete intents to the parent via callbacks.
  import { createT, formatDate } from '$lib/i18n';
  import type { Milestone } from '$lib/types/entities';

  interface Props {
    items: Milestone[];
    onEdit?: (milestone: Milestone) => void;
    onDelete?: (milestone: Milestone) => void;
    issueHref?: (id: number, state: 'open' | 'closed' | 'all') => string | undefined;
    repositoryInfo?: (id: number) => { label: string; href?: string } | undefined;
  }

  let { items, onEdit, onDelete, issueHref, repositoryInfo }: Props = $props();

  const t = createT();
</script>

<div class="milestones-grid">
  {#each items as milestone (milestone.id)}
    {@const repository = repositoryInfo?.(milestone.id)}
    {@const allIssues = issueHref?.(milestone.id, 'all')}
    <div class="milestone-card surface">
      <div class="milestone-info">
        <div class="milestone-text">
          {#if repository?.href}
            <a class="milestone-repository" href={repository.href}>{repository.label}</a>
          {:else if repository}
            <span class="milestone-repository">{repository.label}</span>
          {/if}
          <div class="milestone-title-row">
            {#if allIssues}
              <a class="milestone-name" href={allIssues}>{milestone.title}</a>
            {:else}
              <span class="milestone-name">{milestone.title}</span>
            {/if}
            <span class="state-badge" class:closed={milestone.state === 'closed'}>
              {milestone.state === 'closed' ? t('issues.milestones.closed', 'Closed') : t('issues.milestones.open', 'Open')}
            </span>
          </div>
          {#if milestone.description}
            <span class="milestone-desc">{milestone.description}</span>
          {/if}
          {#if milestone.due_date}
            <span class="milestone-due">{t('issues.milestones.due', { date: formatDate(milestone.due_date) })}</span>
          {/if}
        </div>
      </div>
      <div class="milestone-progress">
        {#if milestone.open_issues !== undefined || milestone.closed_issues !== undefined}
          {@const open = milestone.open_issues ?? 0}
          {@const closed = milestone.closed_issues ?? 0}
          {@const total = open + closed}
          {@const openIssues = issueHref?.(milestone.id, 'open')}
          {@const closedIssues = issueHref?.(milestone.id, 'closed')}
          <div class="progress-track" role="progressbar" aria-label={t('issues.milestones.progress')}
            aria-valuenow={closed} aria-valuemin={0} aria-valuemax={total || 1}>
            <div class="progress-fill" style:width={total > 0 ? `${Math.round((closed / total) * 100)}%` : '0%'}></div>
          </div>
          <div class="progress-counts">
            {#if openIssues}
              <a href={openIssues}>{t('settings.milestone_open_count', { n: open })}</a>
            {:else}
              <span>{t('settings.milestone_open_count', { n: open })}</span>
            {/if}
            {#if closedIssues}
              <a href={closedIssues}>{t('settings.milestone_closed_count', { n: closed })}</a>
            {:else}
              <span>{t('settings.milestone_closed_count', { n: closed })}</span>
            {/if}
          </div>
        {/if}
      </div>
      {#if onEdit || onDelete}
        <div class="milestone-actions">
          {#if onEdit}
            <button class="btn-icon" type="button" onclick={() => onEdit?.(milestone)} title={t('settings.edit_milestone')}>✏️</button>
          {/if}
          {#if onDelete}
            <button class="btn-icon" type="button" onclick={() => onDelete?.(milestone)} title={t('settings.delete_milestone')}>🗑️</button>
          {/if}
        </div>
      {/if}
    </div>
  {/each}
</div>

<style>
  .milestones-grid {
    display: flex;
    flex-direction: column;
    gap: 0.75rem;
  }

  .milestone-card {
    display: flex;
    justify-content: space-between;
    align-items: center;
    gap: 12px;
    padding: 1rem;
    transition: all 0.2s;
  }

  .milestone-card:hover {
    border-color: var(--accent);
  }

  .milestone-info {
    display: flex;
    align-items: center;
    gap: 0.75rem;
    min-width: 0;
  }

  .milestone-text {
    display: flex;
    flex-direction: column;
    gap: 0.25rem;
    min-width: 0;
  }

  .milestone-title-row {
    display: flex;
    align-items: center;
    gap: 0.5rem;
    flex-wrap: wrap;
  }

  .milestone-name {
    font-weight: 600;
    color: var(--text-primary);
    font-size: 0.95rem;
    overflow-wrap: anywhere;
  }

  a.milestone-name { color: var(--accent); }
  .milestone-repository { font-size: 0.8rem; color: var(--text-secondary); overflow-wrap: anywhere; }
  a.milestone-repository { color: var(--accent); }

  .state-badge {
    font-size: 0.75rem;
    padding: 0.1rem 0.5rem;
    border-radius: 10px;
    color: var(--green);
    background: rgba(26, 127, 55, 0.12);
    text-transform: capitalize;
  }

  .state-badge.closed {
    color: var(--red);
    background: rgba(207, 34, 46, 0.12);
  }

  .milestone-desc {
    color: var(--text-secondary);
    font-size: 0.85rem;
    overflow-wrap: anywhere;
  }

  .milestone-due {
    color: var(--text-secondary);
    font-size: 0.8rem;
  }

  .milestone-progress {
    display: flex;
    flex-direction: column;
    gap: 4px;
    min-width: 180px;
    max-width: 220px;
    flex-shrink: 0;
  }

  .progress-track {
    height: 6px;
    border-radius: 3px;
    background: var(--bg-hover);
    overflow: hidden;
  }

  .progress-fill {
    height: 100%;
    border-radius: 3px;
    background: var(--green);
    transition: width 0.3s ease;
  }

  .progress-counts {
    display: flex;
    justify-content: space-between;
    font-size: 0.75rem;
    color: var(--text-muted);
  }

  .milestone-actions {
    display: flex;
    gap: 0.5rem;
    opacity: 0;
    transition: opacity 0.2s;
    flex-shrink: 0;
  }

  .milestone-card:hover .milestone-actions, .milestone-card:focus-within .milestone-actions {
    opacity: 1;
  }

  @media (max-width: 620px) {
    .milestone-card { display: grid; justify-content: stretch; }
    .milestone-progress { min-width: 0; max-width: none; }
    .milestone-actions { opacity: 1; }
  }
</style>
