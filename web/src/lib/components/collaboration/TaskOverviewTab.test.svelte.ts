import { describe, it, expect, vi } from 'vitest';
import { render, screen } from '@testing-library/svelte';
import type { CollabSession, CollabTask, CompletionStatus } from '$lib/api/collaboration';

vi.mock('$lib/components/collaboration/ConditionsCard.svelte', async () => ({
  default: (await import('../../../test-stubs/OpsEmptyStub.svelte')).default,
}));
vi.mock('$lib/components/collaboration/ReassignForm.svelte', async () => ({
  default: (await import('../../../test-stubs/OpsEmptyStub.svelte')).default,
}));
vi.mock('$lib/i18n', () => {
  const t = (key: string, params?: Record<string, unknown>) =>
    params && typeof params === 'object' ? `${key} ${JSON.stringify(params)}` : key;
  return { createT: () => t, t };
});

import TaskOverviewTab from './TaskOverviewTab.svelte';

function makeTask(over: Partial<CollabTask> = {}): CollabTask {
  return {
    id: 'task-11112222',
    title: 'Implement URL sync',
    description: 'Task overview description',
    status: 'in_progress',
    owner_session_id: 'sess-1111',
    branch: 'feat/p2-url-sync',
    paths: ['web/src/routes/explore/+page.svelte'],
    paths_declared_at: '2026-11-27T01:00:00Z',
    issue_number: 42,
    pr_number: 77,
    version: 3,
    last_message_seq: 9,
    created_at: '2026-11-27T00:00:00Z',
    updated_at: '2026-11-27T02:00:00Z',
    origin: 'user_content',
    ...over,
  };
}

function makeCompletion(over: Partial<CompletionStatus> = {}): CompletionStatus {
  return {
    task_id: 'task-11112222',
    task_version: 3,
    declared_status: 'done',
    conditions: [
      {
        id: 'ci_passed',
        status: 'unsatisfied',
        detail: 'Pipeline failed on head commit',
        evidence: [
          {
            verification: 'ci',
            pipeline_id: 101,
            status: 'failed',
            commit_sha: 'abcdef123456',
            ref_name: 'main',
            finished_at: '2026-11-27T02:00:00Z',
            resolved_at: '2026-11-27T02:01:00Z',
          },
        ],
      },
    ],
    overall: 'unsatisfied',
    declared_done_without_evidence: true,
    observed_branch_head: 'abcdef123456',
    evaluated_at: '2026-11-27T02:01:00Z',
    defined: null,
    ...over,
  };
}

describe('TaskOverviewTab.svelte', () => {
  it('renders task facts, session badge, links, and completion evidence', () => {
    const sessions = new Map<string, CollabSession>([
      [
        'sess-1111',
        {
          id: 'sess-1111',
          display_name: 'Agent Alpha',
          client_kind: 'cli',
          state: 'online',
          created_at: '2026-11-27T00:00:00Z',
          last_seen_at: '2026-11-27T02:00:00Z',
          expires_at: '2026-11-28T00:00:00Z',
          ended_at: null,
          origin: 'session',
        },
      ],
    ]);

    render(TaskOverviewTab, {
      props: {
        owner: 'alice',
        repo: 'demo',
        taskId: 'task-11112222',
        task: makeTask(),
        sessions,
        sessionLabel: (id) => (id ? 'Agent Alpha (cli)' : 'unowned'),
        completion: makeCompletion(),
        completionError: '',
        onCompletionChanged: vi.fn(),
        onTaskChanged: vi.fn(),
      },
    });

    expect(screen.getByText('Agent Alpha (cli)')).toBeInTheDocument();
    expect(screen.getByText('feat/p2-url-sync')).toBeInTheDocument();
    expect(screen.getByText('web/src/routes/explore/+page.svelte')).toBeInTheDocument();
    expect(screen.getByRole('link', { name: '#42' })).toHaveAttribute('href', '/alice/demo/issues/42');
    expect(screen.getByRole('link', { name: 'PR #77' })).toHaveAttribute('href', '/alice/demo/pulls/77');
    expect(screen.getByText('Task overview description')).toBeInTheDocument();
    expect(screen.getByText('collab.completion.done_without_evidence')).toBeInTheDocument();
    expect(screen.getByText('Pipeline failed on head commit')).toBeInTheDocument();
    expect(screen.getAllByText(/abcdef12/)).toHaveLength(2);
  });

  it('handles missing links/paths gracefully', () => {
    render(TaskOverviewTab, {
      props: {
        owner: 'alice',
        repo: 'demo',
        taskId: 'task-11112222',
        task: makeTask({
          owner_session_id: null,
          branch: null,
          paths: [],
          paths_declared_at: null,
          issue_number: null,
          pr_number: null,
          description: null,
        }),
        sessions: null,
        sessionLabel: () => 'collab.unowned',
        completion: null,
        completionError: 'failed loading completion',
        onCompletionChanged: vi.fn(),
        onTaskChanged: vi.fn(),
      },
    });

    expect(screen.getByText('collab.unowned')).toBeInTheDocument();
    expect(screen.getByText('collab.paths_declared_unknown')).toBeInTheDocument();
    expect(screen.getByText('failed loading completion')).toBeInTheDocument();
  });
});
