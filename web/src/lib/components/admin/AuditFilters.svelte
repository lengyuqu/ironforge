<script lang="ts" module>
  export interface AuditFilterValues {
    action: string;
    resource_type: string;
    user_id: string;
    on_behalf_of_user_id: string;
    start_time: string;
    end_time: string;
  }
</script>

<script lang="ts">
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import { createT } from '$lib/i18n';
  import { toDateTimeInput } from '$lib/utils/dateTimeInput';

  const t = createT();
  let { filters, onApply, onClear }: {
    filters: AuditFilterValues;
    onApply: (filters: AuditFilterValues) => void;
    onClear: () => void;
  } = $props();
  let error = $state('');

  const commonActions = [
    'user.login', 'user.register', 'repo.create', 'repo.delete', 'repo.fork', 'repo.transfer',
    'org.create', 'org.update', 'org.delete', 'org.add_member', 'org.remove_member',
    'admin.update_user', 'admin.delete_user', 'admin.delete_org',
  ];
  const hasFilters = $derived(Object.values(filters).some(Boolean));

  $effect(() => { filters; error = ''; });

  function resolveDate(value: string, appliedValue: string): string | null {
    if (!value) return '';
    if (value === toDateTimeInput(appliedValue)) return appliedValue;
    const date = new Date(value);
    return Number.isFinite(date.getTime()) ? date.toISOString() : null;
  }

  function apply(event: SubmitEvent & { currentTarget: HTMLFormElement }) {
    event.preventDefault();
    error = '';
    const data = new FormData(event.currentTarget);
    const input = (key: keyof AuditFilterValues) => String(data.get(key) ?? '').trim();
    const user = input('user_id');
    const subject = input('on_behalf_of_user_id');
    if ([user, subject].some((id) => id && !/^[1-9][0-9]*$/.test(id))) {
      error = t('admin.audit.invalid_account');
      return;
    }
    const start = resolveDate(input('start_time'), filters.start_time);
    const end = resolveDate(input('end_time'), filters.end_time);
    if (start === null || end === null) {
      error = t('admin.login_attempts.invalid_time');
      return;
    }
    if (start && end && Date.parse(start) > Date.parse(end)) {
      error = t('admin.login_attempts.invalid_range');
      return;
    }
    onApply({
      action: input('action'), resource_type: input('resource_type'),
      user_id: user, on_behalf_of_user_id: subject, start_time: start, end_time: end,
    });
  }
</script>

<form class="filters gh-card" onsubmit={apply}>
  <div>
    <label for="audit-action">{t('admin.audit.fields.action')}</label>
    <input id="audit-action" name="action" list="audit-actions" value={filters.action} />
    <datalist id="audit-actions">
      {#each commonActions as action (action)}<option value={action}></option>{/each}
    </datalist>
  </div>
  <div>
    <label for="audit-resource">{t('admin.audit.fields.resource_type')}</label>
    <input id="audit-resource" name="resource_type" list="audit-resources" value={filters.resource_type} />
    <datalist id="audit-resources">
      <option value="user" label={t('admin.audit.resource_user')}></option>
      <option value="repo" label={t('admin.audit.resource_repo')}></option>
      <option value="org" label={t('admin.audit.resource_org')}></option>
    </datalist>
  </div>
  <div>
    <label for="audit-actor">{t('admin.audit.actor_id')}</label>
    <input id="audit-actor" name="user_id" inputmode="numeric" value={filters.user_id} />
  </div>
  <div>
    <label for="audit-subject">{t('admin.audit.subject_id')}</label>
    <input id="audit-subject" name="on_behalf_of_user_id" inputmode="numeric" value={filters.on_behalf_of_user_id} />
  </div>
  <div>
    <label for="audit-start">{t('admin.login_attempts.start_time')}</label>
    <input id="audit-start" name="start_time" type="datetime-local" value={toDateTimeInput(filters.start_time)} />
  </div>
  <div>
    <label for="audit-end">{t('admin.login_attempts.end_time')}</label>
    <input id="audit-end" name="end_time" type="datetime-local" value={toDateTimeInput(filters.end_time)} />
  </div>
  <div class="filter-actions">
    <button class="btn-primary" type="submit">{t('admin.login_attempts.apply')}</button>
    {#if hasFilters}
      <button class="btn-outline" type="button" onclick={onClear}>{t('admin.audit.clear_filters')}</button>
    {/if}
  </div>
</form>

{#if error}<ErrorBanner message={error} />{/if}

<style>
  .filters { display: grid; grid-template-columns: repeat(auto-fit, minmax(min(100%, 12rem), 1fr)); gap: 12px; padding: 12px; margin-bottom: 16px; align-items: end; }
  .filters > div { display: grid; gap: 6px; min-width: 0; }
  .filters input { width: 100%; min-width: 0; }
  .filters .filter-actions { display: flex; flex-wrap: wrap; grid-column: 1 / -1; gap: 8px; }
</style>
