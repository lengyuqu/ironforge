<script lang="ts">
  import { toErrorMessage } from '$lib/utils/error';
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import Pagination from '$lib/components/Pagination.svelte';
  import { goto } from '$app/navigation';
  import { page } from '$app/state';
  import { issues, labels, milestones, type IssueConfig, type IssueTemplate } from '$lib/api/client.svelte';
  import type { IssueForm, IssueSort } from '$lib/api/issues';
  import type { Issue, Label, Milestone } from '$lib/types/entities';
  import IssueFilterTabs from '$lib/components/issues/IssueFilterTabs.svelte';
  import IssueList from '$lib/components/issues/IssueList.svelte';
  import IssueTemplateChooser from '$lib/components/issues/IssueTemplateChooser.svelte';
  import IssueCreateForm from '$lib/components/issues/IssueCreateForm.svelte';
  import { getUser } from '$lib/stores/auth.svelte';
  import { getRepoContext } from '$lib/stores/repoContext.svelte';
  import { createT } from '$lib/i18n';
  import { createLatest } from '$lib/utils/latest';
  import { buildQueryHref, readEnumParam, readPageParam } from '$lib/utils/urlQuery';

  const t = createT();
  const repoContext = getRepoContext();
  const PER_PAGE = 20;
  const ISSUE_STATES = ['open', 'closed', 'all'] as const;
  const ISSUE_SORTS = ['newest', 'oldest', 'recently_updated', 'least_recently_updated'] as const satisfies readonly IssueSort[];

  let owner = $derived(page.params.owner!);
  let repo = $derived(page.params.repo!);

  let issueList = $state<Issue[]>([]);
  let loading = $state(true);
  let error = $state('');
  let filterState = $derived(readEnumParam(page.url, 'state', 'open', ISSUE_STATES));
  const keyword = $derived(page.url.searchParams.get('q')?.trim() ?? '');
  const sortOrder = $derived(readEnumParam(page.url, 'sort', 'newest', ISSUE_SORTS));
  // Milestone filter (M2-2 A1): '' = no constraint, 'none' = no milestone, else String(id).
  let milestoneFilter = $derived(page.url.searchParams.get('milestone') ?? '');
  let labelFilter = $derived(page.url.searchParams.get('label_id') ?? '');
  let assigneeFilter = $derived(page.url.searchParams.get('assignee') ?? '');
  let viewer = $derived(getUser()?.username ?? '');
  let currentPage = $derived(readPageParam(page.url));
  let total = $state(0);
  let milestoneList = $state<Milestone[]>([]);
  let labelList = $state<Label[]>([]);

  const issuesLatest = createLatest();
  const milestonesLatest = createLatest();
  const labelsLatest = createLatest();
  const templatesLatest = createLatest();

  let showCreate = $state(false);
  let showChooser = $state(false);
  let loadingTemplates = $state(false);
  let issueTemplates = $state<IssueTemplate[]>([]);
  let templateConfig = $state<IssueConfig>({ blank_issues_enabled: true, contact_links: [] });
  let configWarning = $state('');

  // 模板预填字段（chooseTemplate 时写入，传给 CreateForm 作为初始值）
  let draftTitle = $state('');
  let draftBody = $state('');
  let draftLabels = $state('');
  let draftAssignees = $state('');
  let draftForm = $state<{ file_name: string; form: IssueForm }>();
  let draftKey = $state(0);

  $effect(() => {
    void loadIssues();
    return issuesLatest.invalidate;
  });

  $effect(() => {
    void loadMilestones();
    void loadLabels();
  });

  $effect(() => {
    if (owner && repo) {
      showCreate = false;
      showChooser = false;
      loadingTemplates = false;
    }
    return templatesLatest.invalidate;
  });

  async function loadIssues() {
    const reqOwner = owner;
    const reqRepo = repo;
    const reqState = filterState;
    const reqMilestone = milestoneFilter;
    const reqLabel = labelFilter;
    const reqAssignee = assigneeFilter;
    const reqPage = currentPage;
    const reqKeyword = keyword;
    const reqSort = sortOrder;
    const isCurrent = issuesLatest.begin();
    try {
      loading = true;
      error = '';
      const res = await issues.list(
        reqOwner,
        reqRepo,
        reqState,
        reqPage,
        PER_PAGE,
        undefined,
        reqAssignee || undefined,
        reqMilestone || undefined,
        reqLabel || undefined,
        { q: reqKeyword, sort: reqSort, signal: isCurrent.signal },
      );
      if (!isCurrent()) return;
      const lastPage = res.pagination?.total_pages ?? 1;
      if (reqPage > lastPage) {
        void changePage(lastPage, true);
        return;
      }
      issueList = res.data;
      total = res.pagination?.total ?? res.data.length;
    } catch (e) {
      if (!isCurrent()) return;
      error = toErrorMessage(e, t('common.unknown_error'));
    } finally {
      if (isCurrent()) {
        loading = false;
      }
    }
  }

  async function loadLabels() {
    const reqOwner = owner;
    const reqRepo = repo;
    const isCurrent = labelsLatest.begin();
    try {
      const list = await labels.list(reqOwner, reqRepo);
      if (isCurrent()) labelList = list;
    } catch {
      if (isCurrent()) labelList = [];
    }
  }

  async function loadMilestones() {
    const reqOwner = owner;
    const reqRepo = repo;
    const isCurrent = milestonesLatest.begin();
    try {
      const list = await milestones.list(reqOwner, reqRepo);
      if (!isCurrent()) return;
      milestoneList = list;
    } catch {
      if (!isCurrent()) return;
      // Milestone filter is progressive enhancement — hide the row on failure.
      milestoneList = [];
    }
  }

  function changeFilter(next: string) {
    void goto(buildQueryHref(page.url, { state: next === 'open' ? null : next, page: null }), {
      keepFocus: true,
      noScroll: true,
    });
  }

  function changeMilestone(next: string) {
    void goto(buildQueryHref(page.url, { milestone: next || null, page: null }), {
      keepFocus: true,
      noScroll: true,
    });
  }

  function changeLabel(next: string) {
    void goto(buildQueryHref(page.url, { label_id: next || null, page: null }), {
      keepFocus: true,
      noScroll: true,
    });
  }

  function changeAssignee(checked: boolean) {
    void goto(buildQueryHref(page.url, { assignee: checked ? viewer : null, page: null }), {
      keepFocus: true,
      noScroll: true,
    });
  }

  function changePage(nextPage: number, replaceState = false) {
    return goto(buildQueryHref(page.url, { page: nextPage === 1 ? null : nextPage }), {
      keepFocus: true,
      replaceState,
      noScroll: replaceState,
    });
  }

  function search(event: SubmitEvent & { currentTarget: HTMLFormElement }) {
    event.preventDefault();
    const values = new FormData(event.currentTarget);
    const sort = String(values.get('sort') ?? '');
    const href = buildQueryHref(page.url, {
      q: String(values.get('q') ?? '').trim(),
      sort: sort === 'newest' ? null : sort,
      page: null,
    });
    if (href === page.url.pathname + page.url.search) {
      void loadIssues();
    } else {
      void goto(href, { keepFocus: true, noScroll: true });
    }
  }

  async function openCreate() {
    if (showCreate || showChooser) {
      showCreate = false;
      showChooser = false;
      return;
    }
    if (loadingTemplates) return;
    const current = templatesLatest.begin();
    const reqOwner = owner;
    const reqRepo = repo;
    loadingTemplates = true;
    configWarning = '';
    try {
      const [templates, config] = await Promise.allSettled([
        issues.templates(reqOwner, reqRepo, current.signal),
        issues.templateConfig(reqOwner, reqRepo, current.signal),
      ]);
      if (!current()) return;
      issueTemplates = templates.status === 'fulfilled' ? templates.value : [];
      templateConfig = config.status === 'fulfilled' ? config.value : { blank_issues_enabled: true, contact_links: [] };
      if (config.status === 'rejected') {
        const warning = await loadConfigError(reqOwner, reqRepo, current.signal);
        if (!current()) return;
        configWarning = warning;
      } else if (templates.status === 'rejected') {
        configWarning = t('issues.templates.load_failed');
      }
      if (configWarning || !templateConfig.blank_issues_enabled || issueTemplates.length || templateConfig.contact_links.length) {
        showChooser = true;
      } else {
        chooseTemplate();
      }
    } finally {
      if (current()) loadingTemplates = false;
    }
  }

  async function loadConfigError(reqOwner: string, reqRepo: string, signal: AbortSignal): Promise<string> {
    try {
      const result = await issues.validateTemplateConfig(reqOwner, reqRepo, signal);
      if (!result.valid && result.message) return `${t('issues.templates.invalid_config')} ${result.message}`;
    } catch {
      // validate endpoint itself unavailable — generic message
    }
    return t('issues.templates.load_failed', 'Failed to load issue templates.');
  }

  function chooseTemplate(template?: IssueTemplate) {
    draftTitle = template?.title || '';
    draftBody = template?.content || '';
    draftLabels = template?.labels?.join(', ') || '';
    const canApplyAssignees = !template?.form || repoContext?.repoInfo?.viewer_can_write;
    draftAssignees = canApplyAssignees ? template?.assignees?.join(', ') || '' : '';
    draftForm = template?.form ? { file_name: template.file_name, form: template.form } : undefined;
    draftKey += 1;
    showChooser = false;
    showCreate = true;
  }

  function handleFormCancel() {
    showCreate = false;
    if (draftForm) {
      void openCreate();
    } else if (issueTemplates.length > 0 || templateConfig.contact_links.length > 0) {
      showChooser = true;
    }
  }

  async function handleCreated(number: number) {
    showCreate = false;
    await goto(`/${owner}/${repo}/issues/${number}`);
  }
</script>

<svelte:head>
  <title>{t('issues.title')} · {owner}/{repo} · IronForge</title>
</svelte:head>

<div class="gh-toolbar issues-toolbar">
  <div>
    <IssueFilterTabs
      filter={filterState}
      onFilterChange={changeFilter}
      milestones={milestoneList}
      milestoneFilter={milestoneFilter}
      onMilestoneChange={changeMilestone}
    />
    <div class="issue-filters">
      {#if labelList.length || labelFilter}
        <label>
          {t('issues.filter_label')}
          <select value={labelFilter} onchange={(event) => changeLabel(event.currentTarget.value)}>
            <option value="">{t('common.all')}</option>
            {#each labelList as label (label.id)}
              <option value={String(label.id)}>{label.name}</option>
            {/each}
            {#if labelFilter && !labelList.some((label) => String(label.id) === labelFilter)}
              <option value={labelFilter}>{labelFilter}</option>
            {/if}
          </select>
        </label>
      {/if}
      {#if viewer}
        <label>
          <input type="checkbox" checked={assigneeFilter === viewer}
            onchange={(event) => changeAssignee(event.currentTarget.checked)} />
          {t('issues.assigned_to_me')}
        </label>
      {/if}
    </div>
  </div>
  <div class="issue-actions">
    <a class="btn-outline" href={`/${owner}/${repo}/labels`}>{t('settings.labels')}</a>
    <a class="btn-outline" href={`/${owner}/${repo}/milestones`}>{t('settings.milestones')}</a>
    <button class="btn-primary" disabled={loadingTemplates} onclick={openCreate}>
      {loadingTemplates ? t('common.loading') : t('issues.new')}
    </button>
  </div>
</div>

<form class="issue-search" role="search" onsubmit={search}>
  <label class="issue-keyword">
    {t('issues.list_search.keyword')}
    <input type="search" name="q" value={keyword} maxlength="200" />
  </label>
  <label>
    {t('issues.list_search.sort_by')}
    <select name="sort" value={sortOrder}>
      {#each ISSUE_SORTS as option (option)}
        <option value={option}>{t(`issues.list_search.sort.${option}`)}</option>
      {/each}
    </select>
  </label>
  <button class="btn-outline" type="submit">{t('nav.search')}</button>
  {#if keyword}
    <a href={buildQueryHref(page.url, { q: null, page: null })}>{t('issues.list_search.clear')}</a>
  {/if}
</form>

{#if showChooser}
  <IssueTemplateChooser
    templates={issueTemplates}
    config={templateConfig}
    warning={configWarning}
    onChoose={chooseTemplate}
    onClose={() => (showChooser = false)}
  />
{/if}

{#if showCreate}
  {#key draftKey}
    <IssueCreateForm
      {owner}
      {repo}
      initialTitle={draftTitle}
      initialBody={draftBody}
      initialLabels={draftLabels}
      initialAssignees={draftAssignees}
      templateForm={draftForm}
      onCreated={handleCreated}
      onCancel={handleFormCancel}
    />
  {/key}
{/if}

{#if error}
  <ErrorBanner message={error} />
{:else}
  <IssueList {owner} {repo} issues={issueList} {loading} filter={filterState}
    emptyTitle={keyword ? t('issues.list_search.empty') : undefined} />
  {#if !loading}<Pagination {total} page={currentPage} perPage={PER_PAGE} onPageChange={changePage} />{/if}
{/if}

<style>
  .issues-toolbar {
    display: flex;
    align-items: flex-start;
    gap: 12px;
    flex-wrap: wrap;
    justify-content: space-between;
    margin-bottom: 16px;
  }

  .issue-actions, .issue-filters, .issue-filters label {
    display: flex;
    align-items: center;
    gap: 8px;
    flex-wrap: wrap;
  }
  .issue-filters { margin-top: 8px; gap: 14px; }
  .issue-filters label { font-size: 0.8rem; color: var(--text-secondary); }

  .issue-search { display: flex; flex-wrap: wrap; align-items: end; gap: 8px 12px; margin-bottom: 16px; }
  .issue-search label { display: grid; gap: 6px; min-width: 0; }
  .issue-keyword { flex: 1 1 14rem; max-width: 28rem; }
  .issue-search input, .issue-search select { min-width: 0; width: 100%; }
  .issue-search a { align-self: center; }
</style>
