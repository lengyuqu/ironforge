import { describe, it, expect, vi } from 'vitest';
import { render, screen, fireEvent } from '@testing-library/svelte';
import type { Diagnosis } from '$lib/api/collaboration';

vi.mock('$lib/components/collaboration/BudgetCard.svelte', async () => ({
  default: (await import('../../../test-stubs/OpsEmptyStub.svelte')).default,
}));
vi.mock('$lib/i18n', () => {
  const t = (key: string, params?: Record<string, unknown>) =>
    params && typeof params === 'object' ? `${key} ${JSON.stringify(params)}` : key;
  return { createT: () => t, t };
});

import TaskOpsTab from './TaskOpsTab.svelte';

function makeDiagnosis(over: Partial<Diagnosis> = {}): Diagnosis {
  return {
    subject: { task_id: 'task-1' },
    as_of: '2026-11-27T02:00:00Z',
    findings: [
      {
        code: 'STALE_DECLARATION',
        confidence: 'established',
        severity: 'attention',
        statement: 'Paths have not been refreshed after latest commits',
        source: { record: 'task', id: 'task-1', fields: ['paths_declared_at'] },
        details: {},
      },
    ],
    not_covered: ['External runtime environment checks'],
    authority: 'hint',
    ...over,
  };
}

describe('TaskOpsTab.svelte', () => {
  it('renders run button before diagnosis exists and invokes callback on click', async () => {
    const onRunDiagnostics = vi.fn();
    render(TaskOpsTab, {
      props: {
        owner: 'alice',
        repo: 'demo',
        taskId: 'task-1',
        diagnosis: null,
        diagnosisLoading: false,
        diagnosisError: '',
        onRunDiagnostics,
      },
    });

    const btn = screen.getByRole('button', { name: 'collab.diag.run' });
    await fireEvent.click(btn);
    expect(onRunDiagnostics).toHaveBeenCalledTimes(1);
  });

  it('renders findings, not_covered items, and rerun button', async () => {
    const onRunDiagnostics = vi.fn();
    render(TaskOpsTab, {
      props: {
        owner: 'alice',
        repo: 'demo',
        taskId: 'task-1',
        diagnosis: makeDiagnosis(),
        diagnosisLoading: false,
        diagnosisError: '',
        onRunDiagnostics,
      },
    });

    expect(screen.getByText('STALE_DECLARATION')).toBeInTheDocument();
    expect(screen.getByText('Paths have not been refreshed after latest commits')).toBeInTheDocument();
    expect(screen.getByText('External runtime environment checks')).toBeInTheDocument();

    await fireEvent.click(screen.getByRole('button', { name: 'collab.diag.rerun' }));
    expect(onRunDiagnostics).toHaveBeenCalledTimes(1);
  });

  it('shows empty findings note and surfaces diagnosisError', () => {
    render(TaskOpsTab, {
      props: {
        owner: 'alice',
        repo: 'demo',
        taskId: 'task-1',
        diagnosis: makeDiagnosis({ findings: [], not_covered: [] }),
        diagnosisLoading: false,
        diagnosisError: 'diagnostics timed out',
        onRunDiagnostics: vi.fn(),
      },
    });

    expect(screen.getByText('collab.diag.none')).toBeInTheDocument();
    expect(screen.getByText('diagnostics timed out')).toBeInTheDocument();
  });
});
