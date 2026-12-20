import { describe, it, expect, vi, beforeEach } from 'vitest';

vi.mock('$lib/components/confirm.svelte', () => ({
  confirmDialog: async (o: { message: string }) => globalThis.confirm(o.message),
  promptDialog: async (o: { message: string }) => globalThis.prompt(o.message),
}));
import { render, screen, fireEvent, waitFor } from '@testing-library/svelte';

const removeAgent = vi.fn();
const updateAgent = vi.fn();

vi.mock('$lib/api/client.svelte', () => ({
  agents: {
    remove: (...a: unknown[]) => removeAgent(...a),
    update: (...a: unknown[]) => updateAgent(...a),
  },
}));

vi.mock('$lib/i18n', () => ({
  createT: () => (key: string, fallbackOrParams?: string | Record<string, unknown>) =>
    typeof fallbackOrParams === 'string' ? fallbackOrParams : key,
}));

import AgentList from './AgentList.svelte';
import type { AgentInfo } from '$lib/api/agents';

const confirmMock = vi.fn(() => true);

function makeAgent(overrides: Partial<AgentInfo> = {}): AgentInfo {
  return {
    id: 3,
    username: 'alice-agent-reviewer',
    kind: 'agent',
    owner_user_id: 1,
    description: 'reviews pull requests',
    is_active: true,
    created_at: '2026-12-01T00:00:00Z',
    ...overrides,
  };
}

function renderList(overrides: Record<string, unknown> = {}) {
  const onRefresh = vi.fn().mockResolvedValue(undefined);
  const onManageTokens = vi.fn();
  render(AgentList, {
    agentList: [makeAgent()],
    loading: false,
    onRefresh,
    onManageTokens,
    ...overrides,
  });
  return { onRefresh, onManageTokens };
}

describe('AgentList.svelte', () => {
  beforeEach(() => {
    removeAgent.mockReset().mockResolvedValue(undefined);
    updateAgent.mockReset().mockResolvedValue(undefined);
    confirmMock.mockClear().mockReturnValue(true);
    vi.stubGlobal('confirm', confirmMock);
    return () => vi.unstubAllGlobals();
  });

  it('shows the empty state and no table when the account owns no agents', () => {
    renderList({ agentList: [] });

    expect(screen.getByText('settings.agents.empty')).toBeInTheDocument();
    expect(document.querySelector('table')).not.toBeInTheDocument();
  });

  it('renders the account, description and active status', () => {
    renderList();

    expect(screen.getByText('alice-agent-reviewer')).toBeInTheDocument();
    expect(screen.getByText('reviews pull requests')).toBeInTheDocument();
    expect(screen.getByText('settings.agents.status_active')).toBeInTheDocument();
  });

  it('deactivates an active agent through the API and reloads', async () => {
    const { onRefresh } = renderList();

    await fireEvent.click(screen.getByText('settings.agents.deactivate'));

    await waitFor(() => expect(updateAgent).toHaveBeenCalledWith('alice-agent-reviewer', { is_active: false }));
    expect(onRefresh).toHaveBeenCalled();
  });

  it('activates a deactivated agent', async () => {
    renderList({ agentList: [makeAgent({ is_active: false })] });

    expect(screen.getByText('settings.agents.status_inactive')).toBeInTheDocument();
    await fireEvent.click(screen.getByText('settings.agents.activate'));

    await waitFor(() => expect(updateAgent).toHaveBeenCalledWith('alice-agent-reviewer', { is_active: true }));
  });

  it('deletes an agent only after the confirmation is accepted', async () => {
    confirmMock.mockReturnValueOnce(false);
    const { onRefresh } = renderList();

    await fireEvent.click(screen.getByText('settings.agents.delete'));
    expect(removeAgent).not.toHaveBeenCalled();

    await fireEvent.click(screen.getByText('settings.agents.delete'));
    await waitFor(() => expect(removeAgent).toHaveBeenCalledWith('alice-agent-reviewer'));
    expect(onRefresh).toHaveBeenCalled();
  });

  it('opens the token panel for the clicked agent', async () => {
    const { onManageTokens } = renderList();

    await fireEvent.click(screen.getByText('settings.agents.manage_tokens'));

    expect(onManageTokens).toHaveBeenCalledWith(expect.objectContaining({ username: 'alice-agent-reviewer' }));
  });
});