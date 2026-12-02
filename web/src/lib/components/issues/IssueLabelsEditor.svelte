<script lang="ts">
  import { onDestroy } from 'svelte';
  import { issues } from '$lib/api/issues';
  import { labels } from '$lib/api/labels';
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import Modal from '$lib/components/Modal.svelte';
  import { createT } from '$lib/i18n';
  import { isLoggedIn } from '$lib/stores/auth.svelte';
  import { getRepoContext } from '$lib/stores/repoContext.svelte';
  import { toErrorMessage } from '$lib/utils/error';
  import { createLatest } from '$lib/utils/latest';

  let { owner, repo, number, onSaved }: {
    owner: string; repo: string; number: number; onSaved: (names: string[]) => void;
  } = $props();

  const t = createT();
  const repoContext = getRepoContext();
  const latest = createLatest();
  const canEdit = $derived(isLoggedIn() && repoContext?.repoInfo?.viewer_can_write === true);
  let open = $state(false);
  let loading = $state(false);
  let saving = $state(false);
  let loadError = $state('');
  let saveError = $state('');
  let original = $state<string[]>([]);
  let selected = $state<string[]>([]);
  let choices = $state<string[]>([]);
  const sameLabels = (a: string[], b: string[]) => a.length === b.length && a.every((name) => b.includes(name));
  const changed = $derived(!sameLabels(original, selected));

  onDestroy(latest.invalidate);

  function close() {
    latest.invalidate();
    open = false;
  }

  async function load() {
    if (!canEdit) return;
    const current = latest.begin();
    open = true;
    loading = true;
    loadError = '';
    saveError = '';
    try {
      const [repoLabels, issue] = await Promise.all([
        labels.list(owner, repo, { signal: current.signal }),
        issues.get(owner, repo, number),
      ]);
      if (!current()) return;
      original = [...new Set(issue.labels ?? [])];
      selected = [...original];
      choices = [...new Set([...repoLabels.map((label) => label.name), ...original])];
    } catch (e) {
      if (current()) loadError = toErrorMessage(e, t('errors.load_failed'));
    } finally {
      if (current()) loading = false;
    }
  }

  async function save() {
    if (!canEdit || !changed || loading || loadError || saving) return;
    const current = latest.begin();
    const next = [...selected];
    saving = true;
    saveError = '';
    try {
      const issue = await issues.get(owner, repo, number);
      if (!current() || !canEdit) return;
      if (!sameLabels(original, [...new Set(issue.labels ?? [])])) {
        saveError = t('issues.labels_changed');
        return;
      }
      const updated = await issues.update(owner, repo, number, { labels: next });
      if (current()) {
        onSaved(updated.labels ?? []);
        open = false;
      }
    } catch (e) {
      if (current()) saveError = toErrorMessage(e, t('errors.update_failed'));
    } finally {
      if (current()) saving = false;
    }
  }
</script>

{#if canEdit}
  <button type="button" class="btn-outline btn-sm edit-labels" onclick={load}>{t('issues.edit_labels')}</button>
{/if}

<Modal {open} onClose={close} title={t('issues.edit_labels')} busy={saving}
  onSubmit={save} submitLabel={t('common.save')} submitDisabled={!canEdit || loading || !!loadError || !changed}>
  {#if loadError}
    <ErrorBanner message={loadError}>
      <button type="button" class="btn-outline btn-sm" onclick={load}>{t('common.retry')}</button>
    </ErrorBanner>
  {:else if loading}
    <p role="status">{t('common.loading')}</p>
  {:else if choices.length}
    {#if saveError}<ErrorBanner message={saveError} />{/if}
    <div class="label-options">
      {#each choices as name (name)}
        <label><input type="checkbox" checked={selected.includes(name)} disabled={saving}
          onchange={(e) => selected = e.currentTarget.checked ? [...selected, name] : selected.filter((label) => label !== name)} />
          <span>{name}</span>
        </label>
      {/each}
    </div>
  {:else}
    <p>{t('settings.no_labels')}</p>
  {/if}
</Modal>

<style>
  .edit-labels { margin-bottom: 12px; }
  .label-options { display: grid; gap: 10px; max-height: 45vh; overflow-y: auto; }
  .label-options label { display: flex; align-items: baseline; gap: 8px; overflow-wrap: anywhere; }
</style>
