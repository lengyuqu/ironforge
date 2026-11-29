<script lang="ts">
  // One collaboration task, read-only except for answering / cancelling
  // questions. Every section loads independently so one failing record does not
  // hide the rest. Client-written fields are rendered as text only (no HTML,
  // no Markdown). Statuses, `blocked_by` and overlaps are declarations or
  // hints, never proof — each section says so.
  import { goto } from '$app/navigation';
  import { page } from '$app/state';
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import LoadingSpinner from '$lib/components/LoadingSpinner.svelte';
  import EmptyState from '$lib/components/EmptyState.svelte';
  import Button from '$lib/components/Button.svelte';
  import { createT } from '$lib/i18n';
  import { toErrorMessage } from '$lib/utils/error';
  import { createLatest } from '$lib/utils/latest';
  import { buildQueryHref, readEnumParam } from '$lib/utils/urlQuery';
  import { ApiError } from '$lib/api/_base.svelte';
  import {
    collaboration,
    loadSessionMap,
    type CollabDecision,
    type CollabHandoff,
    type CollabMessage,
    type CollabQuestion,
    type CollabSession,
    type CollabTask,
    type CompletionStatus,
    type DependencyList,
    type Diagnosis,
    type OverlapItem,
  } from '$lib/api/collaboration';
  import { getUser } from '$lib/stores/auth.svelte';
  import { KNOWN, shortId } from '$lib/utils/collaboration';
  import StatusBadge from '$lib/components/collaboration/StatusBadge.svelte';
  import TaskOverviewTab from '$lib/components/collaboration/TaskOverviewTab.svelte';
  import TaskDiscussionsTab from '$lib/components/collaboration/TaskDiscussionsTab.svelte';
  import TaskRelationsTab from '$lib/components/collaboration/TaskRelationsTab.svelte';
  import TaskActivityTab from '$lib/components/collaboration/TaskActivityTab.svelte';
  import TaskOpsTab from '$lib/components/collaboration/TaskOpsTab.svelte';

  const t = createT();

  let owner = $derived(page.params.owner!);
  let repo = $derived(page.params.repo!);
  let taskId = $derived(page.params.id!);
  let userId = $derived(getUser()?.id ?? null);

  let task = $state<CollabTask | null>(null);
  let taskLoading = $state(true);
  let taskError = $state('');
  let notFound = $state(false);
  let sessions = $state<Map<string, CollabSession> | null>(null);

  // Independent sections
  let completion = $state<CompletionStatus | null>(null);
  let completionError = $state('');
  let deps = $state<DependencyList | null>(null);
  let depsError = $state('');
  let overlaps = $state<OverlapItem[]>([]);
  let overlapsCursor = $state<string | null>(null);
  let overlapsError = $state('');
  let overlapsLoading = $state(true);
  let questions = $state<CollabQuestion[]>([]);
  let questionsCursor = $state<string | null>(null);
  let questionsError = $state('');
  let questionsLoading = $state(true);
  let decisions = $state<CollabDecision[]>([]);
  let decisionsCursor = $state<string | null>(null);
  let decisionsError = $state('');
  let decisionsLoading = $state(true);
  let handoffs = $state<CollabHandoff[]>([]);
  let handoffsCursor = $state<string | null>(null);
  let handoffsError = $state('');
  let handoffsLoading = $state(true);
  let messages = $state<CollabMessage[]>([]);
  let messagesAfter = $state(0);
  let messagesMore = $state(false);
  let messagesError = $state('');
  let messagesLoading = $state(true);
  let diagnosis = $state<Diagnosis | null>(null);
  let diagnosisError = $state('');
  let diagnosisLoading = $state(false);

  const msg = (e: unknown) => toErrorMessage(e, t('common.unknown_error'));

  const sessionsLatest = createLatest();
  const taskLatest = createLatest();
  const completionLatest = createLatest();
  const depsLatest = createLatest();
  const overlapsLatest = createLatest();
  const questionsLatest = createLatest();
  const decisionsLatest = createLatest();
  const handoffsLatest = createLatest();
  const messagesLatest = createLatest();
  const diagnosisLatest = createLatest();

  async function loadTask(): Promise<boolean> {
    const isCurrent = taskLatest.begin();
    taskLoading = true;
    taskError = '';
    notFound = false;
    try {
      const res = await collaboration.getTask(owner, repo, taskId);
      if (!isCurrent()) return false;
      task = res;
      return true;
    } catch (e) {
      if (!isCurrent()) return false;
      task = null;
      if (e instanceof ApiError && e.status === 404) notFound = true;
      else taskError = msg(e);
      return false;
    } finally {
      if (isCurrent()) taskLoading = false;
    }
  }

  /** Re-read the task without the loading state, so the sections below keep their form state. */
  async function refreshTask() {
    const isCurrent = taskLatest.begin();
    try {
      const res = await collaboration.getTask(owner, repo, taskId);
      if (!isCurrent()) return;
      task = res;
    } catch (e) {
      if (!isCurrent()) return;
      taskError = msg(e);
    }
  }

  async function loadCompletion() {
    const isCurrent = completionLatest.begin();
    completionError = '';
    try {
      const res = await collaboration.completionStatus(owner, repo, taskId);
      if (!isCurrent()) return;
      completion = res;
    } catch (e) {
      if (!isCurrent()) return;
      completionError = msg(e);
    }
  }
  async function loadDeps() {
    const isCurrent = depsLatest.begin();
    depsError = '';
    try {
      const res = await collaboration.listDependencies(owner, repo, taskId);
      if (!isCurrent()) return;
      deps = res;
    } catch (e) {
      if (!isCurrent()) return;
      depsError = msg(e);
    }
  }
  async function loadOverlaps(append = false) {
    const isCurrent = overlapsLatest.begin();
    overlapsLoading = true;
    overlapsError = '';
    try {
      const res = await collaboration.listOverlaps(owner, repo, taskId, {
        limit: 25,
        cursor: append ? overlapsCursor : null,
      });
      if (!isCurrent()) return;
      overlaps = append ? [...overlaps, ...res.items] : res.items;
      overlapsCursor = res.next_cursor;
    } catch (e) {
      if (!isCurrent()) return;
      overlapsError = msg(e);
    } finally {
      if (isCurrent()) overlapsLoading = false;
    }
  }
  async function loadQuestions(append = false) {
    const isCurrent = questionsLatest.begin();
    questionsLoading = true;
    questionsError = '';
    try {
      const res = await collaboration.listQuestions(owner, repo, taskId, {
        limit: 25,
        cursor: append ? questionsCursor : null,
      });
      if (!isCurrent()) return;
      questions = append ? [...questions, ...res.items] : res.items;
      questionsCursor = res.next_cursor;
    } catch (e) {
      if (!isCurrent()) return;
      questionsError = msg(e);
    } finally {
      if (isCurrent()) questionsLoading = false;
    }
  }
  async function loadDecisions(append = false) {
    const isCurrent = decisionsLatest.begin();
    decisionsLoading = true;
    decisionsError = '';
    try {
      const res = await collaboration.listDecisions(owner, repo, taskId, {
        limit: 25,
        cursor: append ? decisionsCursor : null,
      });
      if (!isCurrent()) return;
      decisions = append ? [...decisions, ...res.items] : res.items;
      decisionsCursor = res.next_cursor;
    } catch (e) {
      if (!isCurrent()) return;
      decisionsError = msg(e);
    } finally {
      if (isCurrent()) decisionsLoading = false;
    }
  }
  async function loadHandoffs(append = false) {
    const isCurrent = handoffsLatest.begin();
    handoffsLoading = true;
    handoffsError = '';
    try {
      const res = await collaboration.listHandoffs(owner, repo, taskId, {
        limit: 25,
        cursor: append ? handoffsCursor : null,
      });
      if (!isCurrent()) return;
      handoffs = append ? [...handoffs, ...res.items] : res.items;
      handoffsCursor = res.next_cursor;
    } catch (e) {
      if (!isCurrent()) return;
      handoffsError = msg(e);
    } finally {
      if (isCurrent()) handoffsLoading = false;
    }
  }
  async function loadMessages(append = false) {
    const isCurrent = messagesLatest.begin();
    messagesLoading = true;
    messagesError = '';
    try {
      const res = await collaboration.listMessages(owner, repo, taskId, {
        afterSeq: append ? messagesAfter : 0,
        limit: 50,
      });
      if (!isCurrent()) return;
      messages = append ? [...messages, ...res.items] : res.items;
      messagesAfter = res.next_after_seq;
      messagesMore = res.has_more;
    } catch (e) {
      if (!isCurrent()) return;
      messagesError = msg(e);
    } finally {
      if (isCurrent()) messagesLoading = false;
    }
  }
  async function runDiagnostics() {
    const isCurrent = diagnosisLatest.begin();
    diagnosisLoading = true;
    diagnosisError = '';
    try {
      const res = await collaboration.diagnoseTask(owner, repo, taskId);
      if (!isCurrent()) return;
      diagnosis = res;
    } catch (e) {
      if (!isCurrent()) return;
      diagnosisError = msg(e);
    } finally {
      if (isCurrent()) diagnosisLoading = false;
    }
  }

  function resetAndLoad() {
    sessionsLatest.invalidate();
    taskLatest.invalidate();
    completionLatest.invalidate();
    depsLatest.invalidate();
    overlapsLatest.invalidate();
    questionsLatest.invalidate();
    decisionsLatest.invalidate();
    handoffsLatest.invalidate();
    messagesLatest.invalidate();
    diagnosisLatest.invalidate();
    overlapsLoading = questionsLoading = decisionsLoading = handoffsLoading = messagesLoading = diagnosisLoading = false;
    task = completion = deps = diagnosis = null;
    overlaps = questions = decisions = handoffs = messages = [];
    const isCurrentSessions = sessionsLatest.begin();
    loadSessionMap(owner, repo)
      .then((m) => {
        if (isCurrentSessions()) sessions = m;
      })
      .catch(() => {
        if (isCurrentSessions()) sessions = null;
      });
    loadTask().then((ok) => {
      if (!ok || !task) return;
      loadCompletion();
      loadDeps();
      loadOverlaps();
      loadQuestions();
      loadDecisions();
      loadHandoffs();
      loadMessages();
    });
  }

  $effect(() => {
    void owner;
    void repo;
    void taskId;
    resetAndLoad();
  });

  function sessionLabel(id: string | null): string {
    if (!id) return t('collab.unowned');
    const s = sessions?.get(id);
    return s ? `${s.display_name} (${s.client_kind})` : shortId(id);
  }
  const taskHref = (id: string) => `/${owner}/${repo}/collaboration/tasks/${id}`;

  function onQuestionChanged() {
    loadQuestions();
    loadCompletion();
  }

  type TaskTab = 'overview' | 'discussions' | 'relations' | 'activity' | 'ops';
  const TASK_TABS: readonly TaskTab[] = ['overview', 'discussions', 'relations', 'activity', 'ops'];

  let activeTab = $derived(readEnumParam(page.url, 'tab', 'overview', TASK_TABS));

  function selectTab(next: TaskTab) {
    void goto(buildQueryHref(page.url, { tab: next === 'overview' ? null : next }), {
      replaceState: true,
      noScroll: true,
      keepFocus: true,
    });
  }

  let openQuestionCount = $derived(questions.filter((q) => q.status === 'open').length);
  let discussionCount = $derived(questions.length + decisions.length);
  let relationCount = $derived((deps?.dependencies.length ?? 0) + overlaps.length);
  let activityCount = $derived(handoffs.length + messages.length);

  const tabItems = $derived<Array<{ id: TaskTab; label: string; count?: number; highlight?: boolean }>>([
    { id: 'overview', label: t('collab.task.tabs.overview') },
    { id: 'discussions', label: t('collab.task.tabs.discussions'), count: discussionCount, highlight: openQuestionCount > 0 },
    { id: 'relations', label: t('collab.task.tabs.relations'), count: relationCount },
    { id: 'activity', label: t('collab.task.tabs.activity'), count: activityCount },
    { id: 'ops', label: t('collab.task.tabs.ops') },
  ]);
</script>

<svelte:head>
  <title>{task ? task.title : t('collab.task.title')} · {owner}/{repo} · IronForge</title>
</svelte:head>

<p class="back"><a href={`/${owner}/${repo}/collaboration`}>← {t('collab.title')}</a></p>

{#if taskLoading}
  <LoadingSpinner />
{:else if notFound}
  <EmptyState title={t('collab.task.not_found')} />
{:else if taskError}
  <ErrorBanner message={taskError} />
{:else if task}
  <div class="page-header">
    <h1 class="text">{task.title}</h1>
    <div class="head-chips">
      <StatusBadge
        value={task.status}
        prefix="collab.task_status"
        known={KNOWN.taskStatus}
        good={['done']}
        warn={['waiting', 'blocked']}
        title={t('collab.declared_hint')}
      />
      <span class="muted">{t('collab.declared_label')}</span>
    </div>
  </div>
  <p class="intro">{t('collab.intro')}</p>

  {#if openQuestionCount > 0}
    <div class="attention-banner" role="status">
      <span>{t('collab.task.open_questions_banner', { count: openQuestionCount })}</span>
      <Button size="sm" onclick={() => selectTab('discussions')}>
        {t('collab.task.jump_to_discussions')}
      </Button>
    </div>
  {/if}

  <div class="task-tabs" role="tablist" aria-label={t('collab.task.tabs.label')}>
    {#each tabItems as tab (tab.id)}
      <button
        type="button"
        role="tab"
        id={`task-tab-${tab.id}`}
        aria-selected={activeTab === tab.id}
        class="task-tab"
        class:active={activeTab === tab.id}
        onclick={() => selectTab(tab.id)}
      >
        <span>{tab.label}</span>
        {#if tab.count !== undefined}
          <span class="tab-count" class:warn={tab.highlight}>{tab.count}</span>
        {/if}
      </button>
    {/each}
  </div>

  <div role="tabpanel" aria-labelledby={`task-tab-${activeTab}`}>
    {#if activeTab === 'overview'}
      <TaskOverviewTab
        {owner}
        {repo}
        {taskId}
        {task}
        {sessions}
        {sessionLabel}
        {completion}
        {completionError}
        onCompletionChanged={loadCompletion}
        onTaskChanged={refreshTask}
      />
    {:else if activeTab === 'discussions'}
      {#key taskId}
        <TaskDiscussionsTab
          {owner}
          {repo}
          {taskId}
          taskVersion={task.version}
          {userId}
          {sessions}
          {questions}
          {questionsCursor}
          {questionsLoading}
          {questionsError}
          {decisions}
          {decisionsCursor}
          {decisionsLoading}
          {decisionsError}
          {onQuestionChanged}
          onLoadMoreQuestions={() => loadQuestions(true)}
          onDecisionsChanged={loadDecisions}
          onLoadMoreDecisions={() => loadDecisions(true)}
        />
      {/key}
    {:else if activeTab === 'relations'}
      <TaskRelationsTab
        {owner}
        {repo}
        {taskId}
        taskVersion={task.version}
        {sessionLabel}
        {taskHref}
        {deps}
        {depsError}
        {overlaps}
        {overlapsCursor}
        {overlapsLoading}
        {overlapsError}
        onDepsChanged={loadDeps}
        onLoadMoreOverlaps={() => loadOverlaps(true)}
      />
    {:else if activeTab === 'activity'}
      <TaskActivityTab
        {sessionLabel}
        {handoffs}
        {handoffsCursor}
        {handoffsLoading}
        {handoffsError}
        {messages}
        {messagesMore}
        {messagesLoading}
        {messagesError}
        onLoadMoreHandoffs={() => loadHandoffs(true)}
        onLoadMoreMessages={() => loadMessages(true)}
      />
    {:else if activeTab === 'ops'}
      <TaskOpsTab
        {owner}
        {repo}
        {taskId}
        {diagnosis}
        {diagnosisLoading}
        {diagnosisError}
        onRunDiagnostics={runDiagnostics}
      />
    {/if}
  </div>
{/if}

<style>
  .back { margin: 0 0 8px; font-size: 13px; }
  .intro { margin: -8px 0 16px; color: var(--text-secondary); font-size: 13px; max-width: 80ch; }
  h1 { margin: 0; overflow-wrap: anywhere; }
  .head-chips { display: flex; align-items: center; gap: 8px; }
  .attention-banner {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
    flex-wrap: wrap;
    padding: 10px 14px;
    margin-bottom: 16px;
    border: 1px solid color-mix(in srgb, var(--yellow) 45%, transparent);
    border-radius: var(--radius);
    background: var(--yellow-subtle);
    color: var(--text-primary);
    font-size: 13px;
  }
  .task-tabs {
    display: flex;
    gap: 4px;
    flex-wrap: nowrap;
    overflow-x: auto;
    border-bottom: 1px solid var(--border);
    margin-bottom: 20px;
    scrollbar-width: none;
  }
  .task-tabs::-webkit-scrollbar { display: none; }
  .task-tab {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    padding: 8px 12px;
    border: none;
    border-bottom: 2px solid transparent;
    margin-bottom: -1px;
    background: none;
    color: var(--text-secondary);
    font-size: 13.5px;
    font-weight: 500;
    white-space: nowrap;
    flex-shrink: 0;
  }
  .task-tab:hover { color: var(--text-primary); }
  .task-tab.active {
    color: var(--text-primary);
    border-bottom-color: var(--accent);
    font-weight: 600;
  }
  .tab-count {
    padding: 1px 6px;
    border-radius: 999px;
    background: var(--bg-tertiary);
    color: var(--text-secondary);
    font-size: 11px;
    font-weight: 600;
  }
  .tab-count.warn {
    background: var(--yellow-subtle);
    color: var(--yellow);
  }
  .muted { color: var(--text-muted); font-size: 12px; margin: 2px 0; }
  .text { overflow-wrap: anywhere; min-width: 0; }
</style>
