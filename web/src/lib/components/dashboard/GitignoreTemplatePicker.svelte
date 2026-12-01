<script lang="ts">
  import { createT } from '$lib/i18n';

  let { options, selected = $bindable() }: {
    options: { key: string; name: string; description: string }[];
    selected: string[];
  } = $props();

  const t = createT();
  let search = $state('');
  let query = $derived(search.trim().toLowerCase());
  let matches = $derived(options.filter((option) =>
    `${option.name} ${option.key} ${option.description}`.toLowerCase().includes(query)
  ));
  let selection = $derived(selected.map((key) => options.find((option) => option.key === key)?.name ?? key));

  function toggle(key: string, checked: boolean) {
    selected = checked ? [...selected, key] : selected.filter((value) => value !== key);
  }
</script>

<details class="gitignore-picker">
  <summary>
    {t('dashboard.create_form.gitignore_template')}
    <span class="selection">{selection.length ? selection.join(' · ') : t('dashboard.create_form.none')}</span>
  </summary>
  <div class="picker-body">
    <input
      type="search"
      aria-label={t('dashboard.create_form.gitignore_search')}
      placeholder={t('dashboard.create_form.gitignore_search')}
      bind:value={search}
      onkeydown={(event) => { if (event.key === 'Enter' && !event.isComposing) event.preventDefault(); }}
    />
    <div class="template-choices">
      {#each matches as option (option.key)}
        <label class="template-choice">
          <input
            type="checkbox"
            checked={selected.includes(option.key)}
            onchange={(event) => toggle(option.key, event.currentTarget.checked)}
          />
          {option.name}
        </label>
      {:else}
        <span class="selection" role="status">{t('dashboard.create_form.gitignore_no_matches')}</span>
      {/each}
    </div>
  </div>
</details>

<style>
  .gitignore-picker {
    border: 1px solid var(--border);
    border-radius: 6px;
    font-size: 13px;
  }
  summary {
    padding: 0.65rem 0.75rem;
    font-weight: 600;
    cursor: pointer;
  }
  .selection {
    color: var(--text-secondary);
    font-weight: 400;
    overflow-wrap: anywhere;
  }
  summary .selection { margin-inline-start: 0.5rem; }
  .picker-body { padding: 0 0.75rem 0.7rem; }
  .picker-body > input { width: 100%; }
  .template-choices {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(min(9rem, 100%), 1fr));
    gap: 0.125rem 0.5rem;
    margin-top: 0.5rem;
  }
  .template-choice {
    display: flex;
    align-items: center;
    gap: 0.5rem;
    padding: 0.3rem 0.35rem;
    border-radius: 4px;
    cursor: pointer;
  }
  .template-choice:hover { background: var(--bg-hover); }
  .template-choice input { width: auto; margin: 0; }
</style>
