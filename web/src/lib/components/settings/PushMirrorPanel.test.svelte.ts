import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, fireEvent, waitFor } from '@testing-library/svelte';
import type { PushMirror } from '$lib/api/push-mirrors';

const api = vi.hoisted(() => ({
  get: vi.fn(),
  create: vi.fn(),
  update: vi.fn(),
  remove: vi.fn(),
  sync: vi.fn(),
}));
const confirmDialog = vi.hoisted(() => vi.fn());

vi.mock('$lib/api/push-mirrors', () => ({ pushMirrors: api }));
vi.mock('$lib/components/confirm.svelte', () => ({ confirmDialog }));
vi.mock('$lib/i18n', () => {
  const t = (key: string) => key;
  return { createT: () => t, t };
});

import PushMirrorPanel from './PushMirrorPanel.svelte';

function makeMirror(over: Partial<PushMirror> = {}): PushMirror {
  return {
    id: 1,
    repo_id: 9,
    url: 'https://github.com/acme/backup.git',
    push_tags: true,
    trigger_mode: 'on_push',
    status: 'active',
    last_push_at: null,
    last_push_error: null,
    created_at: '2026-11-27T00:00:00Z',
    updated_at: '2026-11-27T00:00:00Z',
    ...over,
  };
}

describe('PushMirrorPanel.svelte', () => {
  beforeEach(() => {
    api.get.mockReset();
    api.create.mockReset();
    api.update.mockReset();
    api.remove.mockReset();
    api.sync.mockReset();
    confirmDialog.mockReset().mockResolvedValue(true);
  });

  it('treats "no push mirror" as unconfigured and validates empty URL before create', async () => {
    api.get.mockRejectedValue(new Error('no push mirror configured'));
    const onChanged = vi.fn();
    render(PushMirrorPanel, { props: { owner: 'alice', repo: 'demo', onChanged } });

    const urlInput = (await screen.findByLabelText('settings.push_mirror.url')) as HTMLInputElement;
    expect(urlInput.value).toBe('');
    expect(screen.queryByText('no push mirror configured')).toBeNull();

    await fireEvent.click(screen.getByRole('button', { name: 'settings.push_mirror.save' }));
    expect(screen.getByText('settings.push_mirror.url_required')).toBeInTheDocument();
    expect(api.create).not.toHaveBeenCalled();

    const savedMirror = makeMirror({ url: 'https://mirror.test/demo.git' });
    api.create.mockResolvedValue(savedMirror);
    await fireEvent.input(urlInput, { target: { value: '  https://mirror.test/demo.git  ' } });
    await fireEvent.click(screen.getByRole('button', { name: 'settings.push_mirror.save' }));

    await waitFor(() =>
      expect(api.create).toHaveBeenCalledWith('alice', 'demo', {
        url: 'https://mirror.test/demo.git',
        push_tags: true,
        trigger_mode: 'on_push',
      }),
    );
    expect(await screen.findByText('settings.push_mirror.saved')).toBeInTheDocument();
    expect(screen.getByText('https://mirror.test/demo.git')).toBeInTheDocument();
    expect(onChanged).toHaveBeenCalledTimes(1);
  });

  it('supports push now, pause/resume toggle, and confirmed deletion', async () => {
    const active = makeMirror();
    api.get.mockResolvedValue(active);
    api.sync.mockResolvedValue({ status: 'ok' });
    api.update.mockResolvedValue(makeMirror({ status: 'paused' }));
    api.remove.mockResolvedValue(undefined);

    render(PushMirrorPanel, { props: { owner: 'alice', repo: 'demo' } });
    expect(await screen.findByText('active')).toBeInTheDocument();

    await fireEvent.click(screen.getByRole('button', { name: 'settings.push_mirror.push_now' }));
    await waitFor(() => expect(api.sync).toHaveBeenCalledWith('alice', 'demo'));
    expect(await screen.findByText('settings.push_mirror.pushed')).toBeInTheDocument();
    expect(api.get).toHaveBeenCalledTimes(2);

    await fireEvent.click(screen.getByRole('button', { name: 'settings.push_mirror.pause' }));
    await waitFor(() =>
      expect(api.update).toHaveBeenCalledWith('alice', 'demo', { status: 'paused' }),
    );
    expect(await screen.findByText('settings.push_mirror.paused')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'settings.push_mirror.resume' })).toBeInTheDocument();

    await fireEvent.click(screen.getByRole('button', { name: 'settings.push_mirror.delete' }));
    expect(confirmDialog).toHaveBeenCalledTimes(1);
    await waitFor(() => expect(api.remove).toHaveBeenCalledWith('alice', 'demo'));
    expect(await screen.findByText('settings.push_mirror.deleted')).toBeInTheDocument();
  });
});
