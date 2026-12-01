import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, fireEvent, waitFor, within } from '@testing-library/svelte';

const webhookCreate = vi.fn();

vi.mock('$lib/api/client.svelte', () => ({
  webhooks: { create: (...a: unknown[]) => webhookCreate(...a) },
}));

const toastSuccess = vi.fn();
const toastError = vi.fn();
vi.mock('$lib/components/toast.svelte', () => ({
  toast: { success: (...a: unknown[]) => toastSuccess(...a), error: (...a: unknown[]) => toastError(...a) },
}));

vi.mock('$lib/i18n', () => ({
  createT: () => (key: string, fallbackOrParams?: string | Record<string, unknown>) =>
    typeof fallbackOrParams === 'string' ? fallbackOrParams : key,
  formatDate: (iso: string) => `fmt(${iso})`,
}));

import WebhookForm from './WebhookForm.svelte';

function renderForm() {
  const onCreated = vi.fn().mockResolvedValue(undefined);
  render(WebhookForm, { owner: 'alice', repo: 'demo', onCreated });
  return { onCreated };
}

describe('WebhookForm.svelte', () => {
  beforeEach(() => {
    webhookCreate.mockReset().mockResolvedValue(undefined);
    toastSuccess.mockClear();
    toastError.mockClear();
  });

  it('renders with push pre-selected and the submit button disabled', () => {
    renderForm();

    const push = screen.getByText('push').closest('label')?.querySelector('input');
    expect(push?.checked).toBe(true);
    const issueOpened = screen.getByText('issue.opened').closest('label')?.querySelector('input');
    expect(issueOpened?.checked).toBe(false);

    // No URL yet → disabled.
    expect(screen.getByText('Add webhook')).toBeDisabled();
  });

  it('toggles events on and off through the checkboxes', async () => {
    renderForm();

    const issueOpened = screen.getByText('issue.opened').closest('label')?.querySelector('input')!;
    await fireEvent.change(issueOpened, { target: { checked: true } });
    expect(issueOpened.checked).toBe(true);

    const push = screen.getByText('push').closest('label')?.querySelector('input')!;
    await fireEvent.change(push, { target: { checked: false } });
    expect(push.checked).toBe(false);
  });

  it('creates a webhook with the entered fields, resets the form and refreshes', async () => {
    const { onCreated } = renderForm();

    fireEvent.input(screen.getByLabelText('Payload URL'), {
      target: { value: '  https://hooks.example/cb  ' },
    });
    fireEvent.input(screen.getByLabelText('Secret'), { target: { value: 's3cret' } });

    await fireEvent.submit(
      screen.getByRole('button', { name: 'Add webhook' }).closest('form')!
    );

    await waitFor(() =>
      expect(webhookCreate).toHaveBeenCalledWith('alice', 'demo', {
        url: 'https://hooks.example/cb',
        channel: 'ironforge',
        content_type: 'json',
        secret: 's3cret',
        active: true,
        events: ['push'],
      })
    );
    expect(toastSuccess).toHaveBeenCalledWith('Webhook created.');
    await waitFor(() => expect(onCreated).toHaveBeenCalledTimes(1));

    // Form resets after a successful create.
    expect(screen.getByLabelText('Payload URL')).toHaveValue('');
    expect(screen.getByLabelText('Secret')).toHaveValue('');
  });

  it('blocks empty URLs with an error toast and no API call', async () => {
    const { onCreated } = renderForm();

    fireEvent.input(screen.getByLabelText('Payload URL'), { target: { value: '' } });
    await fireEvent.submit(
      screen.getByRole('button', { name: 'Add webhook' }).closest('form')!
    );

    expect(toastError).toHaveBeenCalledWith('Enter a payload URL.');
    expect(webhookCreate).not.toHaveBeenCalled();
    expect(onCreated).not.toHaveBeenCalled();
  });

  it('surfaces create failures via an error toast', async () => {
    webhookCreate.mockRejectedValueOnce(new Error('bad host'));
    renderForm();

    fireEvent.input(screen.getByLabelText('Payload URL'), {
      target: { value: 'https://hooks.example/cb' },
    });
    await fireEvent.submit(
      screen.getByRole('button', { name: 'Add webhook' }).closest('form')!
    );

    await waitFor(() => expect(toastError).toHaveBeenCalledWith('bad host'));
  });

  it('offers the collaboration events and sends the ones that are ticked', async () => {
    webhookCreate.mockResolvedValue({});
    renderForm();

    fireEvent.input(screen.getByLabelText('Payload URL'), {
      target: { value: 'https://hooks.example/cb' },
    });
    await fireEvent.click(screen.getByLabelText('collab.question.asked'));
    await fireEvent.click(screen.getByLabelText('collab.task.blocked'));
    await fireEvent.submit(
      screen.getByRole('button', { name: 'Add webhook' }).closest('form')!
    );

    await waitFor(() => expect(webhookCreate).toHaveBeenCalled());
    const events = webhookCreate.mock.calls.at(-1)![2].events as string[];
    expect(events).toEqual(expect.arrayContaining(['push', 'collab.question.asked', 'collab.task.blocked']));
  });

  it('offers all channels and submits Telegram with the configured chat and topic', async () => {
    renderForm();
    const channel = screen.getByLabelText('settings.webhooks.channel');
    expect(channel.querySelectorAll('option')).toHaveLength(12);
    await fireEvent.change(channel, { target: { value: 'telegram' } });
    expect(screen.queryByLabelText('Payload URL')).not.toBeInTheDocument();
    await fireEvent.input(screen.getByLabelText('settings.webhooks.bot_token'), { target: { value: '123:fixture-token' } });
    await fireEvent.input(screen.getByLabelText('settings.webhooks.chat_id'), { target: { value: '-700' } });
    await fireEvent.input(screen.getByLabelText('settings.webhooks.topic_id'), { target: { value: '92' } });
    await fireEvent.submit(screen.getByRole('button', { name: 'Add webhook' }).closest('form')!);

    await waitFor(() => expect(webhookCreate).toHaveBeenCalledTimes(1));
    const payload = webhookCreate.mock.calls[0][2];
    expect(payload.channel).toBe('telegram');
    const url = new URL(payload.url);
    expect(url.pathname).toBe('/bot123:fixture-token/sendMessage');
    expect(url.searchParams.get('chat_id')).toBe('-700');
    expect(url.searchParams.get('message_thread_id')).toBe('92');
  });

  it('associates inputs with their own labels when the create and edit forms are open together', () => {
    const props = { owner: 'alice', repo: 'demo', onCreated: vi.fn() };
    const create = render(WebhookForm, props);
    const edit = render(WebhookForm, {
      ...props,
      hook: {
        id: 8, repo_id: 1, channel: 'slack', url: 'https://hooks.example',
        content_type: 'json', secret: null, active: true, events: 'push',
        created_at: '', updated_at: '',
      },
    });

    const createUrl = within(create.container).getByLabelText('Payload URL');
    const editUrl = within(edit.container).getByLabelText('Payload URL');
    expect(createUrl.id).not.toBe(editUrl.id);
    expect(editUrl).toHaveValue('');
  });
});
