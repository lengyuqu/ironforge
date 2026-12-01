import { describe, it, expect, vi } from 'vitest';
import { render, screen, fireEvent } from '@testing-library/svelte';

vi.mock('$lib/i18n', () => ({
  createT: () => (key: string) => key,
}));

import AuditFilters, { type AuditFilterValues } from './AuditFilters.svelte';

const empty: AuditFilterValues = {
  action: '', resource_type: '', user_id: '', on_behalf_of_user_id: '', start_time: '', end_time: '',
};

describe('AuditFilters.svelte', () => {
  it('submits exact action and resource values, actor filters and UTC dates', async () => {
    const onApply = vi.fn();
    render(AuditFilters, { filters: empty, onApply, onClear: () => {} });

    await fireEvent.input(screen.getByLabelText('admin.audit.fields.action'), { target: { value: ' agent.create ' } });
    await fireEvent.input(screen.getByLabelText('admin.audit.fields.resource_type'), { target: { value: 'agent' } });
    await fireEvent.input(screen.getByLabelText('admin.audit.actor_id'), { target: { value: '41' } });
    await fireEvent.input(screen.getByLabelText('admin.audit.subject_id'), { target: { value: '7' } });
    await fireEvent.input(screen.getByLabelText('admin.login_attempts.start_time'), { target: { value: '2026-12-01T09:00' } });

    expect(onApply).not.toHaveBeenCalled();
    await fireEvent.click(screen.getByRole('button', { name: 'admin.login_attempts.apply' }));
    expect(onApply).toHaveBeenCalledExactlyOnceWith({
      ...empty, action: 'agent.create', resource_type: 'agent', user_id: '41', on_behalf_of_user_id: '7',
      start_time: new Date('2026-12-01T09:00').toISOString(),
    });
  });

  it('preserves an applied timestamp when its date input is unchanged', async () => {
    const start = '2026-12-01T09:00:22Z';
    const onApply = vi.fn();
    render(AuditFilters, { filters: { ...empty, start_time: start }, onApply, onClear: () => {} });
    await fireEvent.click(screen.getByRole('button', { name: 'admin.login_attempts.apply' }));
    expect(onApply).toHaveBeenCalledWith({ ...empty, start_time: start });
  });

  it('validates invalid accounts and reversed dates before applying', async () => {
    const onApply = vi.fn();
    render(AuditFilters, { filters: empty, onApply, onClear: () => {} });
    const apply = screen.getByRole('button', { name: 'admin.login_attempts.apply' });
    const actor = screen.getByLabelText('admin.audit.actor_id');

    await fireEvent.input(actor, { target: { value: '0' } });
    await fireEvent.click(apply);
    expect(screen.getByRole('alert')).toHaveTextContent('admin.audit.invalid_account');
    await fireEvent.input(actor, { target: { value: '' } });
    await fireEvent.input(screen.getByLabelText('admin.login_attempts.start_time'), { target: { value: '2026-12-02T09:30' } });
    await fireEvent.input(screen.getByLabelText('admin.login_attempts.end_time'), { target: { value: '2026-12-01T09:30' } });
    await fireEvent.click(apply);
    expect(screen.getByRole('alert')).toHaveTextContent('admin.login_attempts.invalid_range');
    expect(onApply).not.toHaveBeenCalled();
  });

  it('clears an active filter on demand', async () => {
    const onClear = vi.fn();
    render(AuditFilters, { filters: { ...empty, user_id: '7' }, onApply: () => {}, onClear });
    await fireEvent.click(screen.getByRole('button', { name: 'admin.audit.clear_filters' }));
    expect(onClear).toHaveBeenCalledTimes(1);
  });
});
