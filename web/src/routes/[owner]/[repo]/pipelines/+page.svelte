<script lang="ts">
  // Pipelines page — orchestrator. Loads the pipeline list and the selected
  // pipeline detail, auto-refreshes while running, and delegates UI to:
  //   PipelineList (sidebar) / PipelineFlow (stage-job visualization) /
  //   JobLogModal (live log viewer)
  import ErrorBanner from '$lib/components/ErrorBanner.svelte';
  import LoadingState from '$lib/components/LoadingState.svelte';
  import EmptyState from '$lib/components/EmptyState.svelte';
  import Pagination from '$lib/components/Pagination.svelte';
  import { goto } from '$app/navigation';
  import { page } from '$app/state';
  import PipelineList from '$lib/components/pipelines/PipelineList.svelte';
  import JobLogModal from '$lib/components/pipelines/JobLogModal.svelte';
  import PipelineDetailPanel from '$lib/components/pipelines/PipelineDetailPanel.svelte';
  import RunPipelineDialog from '$lib/components/pipelines/RunPipelineDialog.svelte';
  import { pipelines } from '$lib/api/client.svelte';
  import { createT } from '$lib/i18n';
  import { toErrorMessage } from '$lib/utils/error';
  import { isFailed, isRunning } from '$lib/utils/pipelineStatus';
  import { createLatest } from '$lib/utils/latest';
  import { buildQueryHref, readPageParam, readPositiveIntParam } from '$lib/utils/urlQuery';
  import { isLoggedIn } from '$lib/stores/auth.svelte';
  import { getRepoContext } from '$lib/stores/repoContext.svelte';
  import type { Pipeline, PipelineDetail, PipelineDetailResponse, PipelineJob } from '$lib/types/entities';

  const t = createT();
  const repoContext = getRepoContext();
  const PER_PAGE = 20;

  let owner = $derived(page.params.owner!);
  let repo = $derived(page.params.repo!);
  let currentPage = $derived(readPageParam(page.url));
  let requestedRun = $derived(readPositiveIntParam(page.url, 'run'));
  let requestedJob = $derived(readPositiveIntParam(page.url, 'job'));
  let returnPull = $derived(readPositiveIntParam(page.url, 'pr'));
  let focusFailure = $derived(page.url.searchParams.get('failed') === '1');
  let pipelineList = $state<Pipeline[]>([]);
  let total = $state(0);
  let selectedPipeline = $state<PipelineDetail | null>(null);
  let loading = $state(true);
  let error = $state('');
  let selectedJob = $state<PipelineJob | null>(null);
  let jobLoadError = $state('');
  let retrying = $state<number | null>(null);
  let showRunDialog = $state(false);
  let approvedJobs = $state<number[]>([]);
  let runId = $derived(requestedRun ?? pipelineList[0]?.id);
  let jobId = $derived(requestedJob ?? (focusFailure && selectedPipeline
    ? selectedPipeline.stages.flatMap((stage) => stage.jobs).find((job) => isFailed(job.status))?.id
    : undefined));

  const listLatest = createLatest();
  const detailLatest = createLatest();
  const jobLatest = createLatest();
  let loadedScope = '';

  function normalizePipelineDetail(detail: PipelineDetailResponse): PipelineDetail {
    return {
      ...detail.pipeline,
      ref: detail.pipeline.ref_name,
      stages: (detail.stages || [])
        .filter((entry) => entry.stage)
        .map((entry) => ({ ...entry.stage!, jobs: entry.jobs || [] })),
    };
  }

  $effect(() => {
    const scope = `${owner}/${repo}`;
    if (scope !== loadedScope) {
      loadedScope = scope;
      pipelineList = [];
      showRunDialog = false;
    }
    void loadPipelines();
    return listLatest.invalidate;
  });

  $effect(() => {
    const reqOwner = owner;
    const reqRepo = repo;
    const id = runId;
    selectedPipeline = null;
    approvedJobs = [];
    if (id != null) void loadRun(reqOwner, reqRepo, id);
    return detailLatest.invalidate;
  });

  $effect(() => {
    selectedJob = null;
    if (runId != null && jobId != null) void loadJob(owner, repo, runId, jobId);
    return jobLatest.invalidate;
  });

  const running = $derived(isRunning(selectedPipeline?.status ?? ''));
  const selectedId = $derived(selectedPipeline?.id);

  $effect(() => {
    if (!running || selectedId == null) return;
    const reqOwner = owner;
    const reqRepo = repo;
    const id = selectedId;
    const timer = setInterval(() => void loadRun(reqOwner, reqRepo, id, false), 5000);
    return () => clearInterval(timer);
  });

  async function loadPipelines() {
    const reqOwner = owner;
    const reqRepo = repo;
    const reqPage = currentPage;
    const isCurrent = listLatest.begin();
    try {
      loading = true;
      error = '';
      const pipeResult = await pipelines.list(reqOwner, reqRepo, reqPage, PER_PAGE);
      if (!isCurrent()) return;
      pipelineList = pipeResult.data;
      total = pipeResult.pagination?.total ?? pipeResult.data.length;
      if (reqPage > 1 && pipeResult.data.length === 0 && total > 0) {
        void goto(buildQueryHref(page.url, { page: null }), {
          replaceState: true,
          keepFocus: true,
          noScroll: true,
        });
        return;
      }
    } catch (e: unknown) {
      if (!isCurrent()) return;
      error = toErrorMessage(e);
    } finally {
      if (isCurrent()) {
        loading = false;
      }
    }
  }

  function changePage(nextPage: number) {
    void goto(buildQueryHref(page.url, { page: nextPage === 1 ? null : nextPage }), {
      keepFocus: true,
    });
  }

  async function loadRun(reqOwner: string, reqRepo: string, id: number, showError = true) {
    const isCurrent = detailLatest.begin();
    try {
      const detail = await pipelines.get(reqOwner, reqRepo, id);
      if (!isCurrent()) return;
      selectedPipeline = normalizePipelineDetail(detail);
    } catch (e: unknown) {
      if (isCurrent() && showError) error = toErrorMessage(e);
    }
  }

  function updateSelection(updates: Parameters<typeof buildQueryHref>[1], replaceState = false) {
    return goto(buildQueryHref(page.url, updates), { noScroll: true, keepFocus: true, replaceState });
  }

  function selectPipeline(id: number) {
    void updateSelection({ run: id, job: null, failed: null });
  }

  async function handleStarted(id: number) {
    showRunDialog = false;
    await updateSelection({ run: id, job: null, failed: null, page: null, pr: null });
    void loadPipelines();
  }

  async function handleRetry(id: number) {
    if (retrying != null) return;
    const reqOwner = owner;
    const reqRepo = repo;
    retrying = id;
    try {
      const run = await pipelines.retry(reqOwner, reqRepo, id);
      if (owner === reqOwner && repo === reqRepo && runId === id) {
        await updateSelection({ run: run.id, job: null, failed: null, page: null });
        void loadPipelines();
      }
    } catch (e: unknown) {
      error = toErrorMessage(e);
    } finally {
      retrying = null;
    }
  }

  async function handleCancel(id: number) {
    try {
      await pipelines.cancel(owner, repo, id);
      if (selectedPipeline) selectedPipeline.status = 'canceled';
    } catch (e: unknown) {
      error = toErrorMessage(e);
    }
  }

  async function handlePlay(jobId: number) {
    if (!selectedPipeline) return;
    try {
      await pipelines.play(owner, repo, selectedPipeline.id, jobId);
      selectedPipeline = normalizePipelineDetail(await pipelines.get(owner, repo, selectedPipeline.id));
    } catch (e: unknown) {
      error = toErrorMessage(e);
    }
  }

  async function rerunJob(jobId: number) {
    const pipelineId = selectedPipeline?.id;
    if (pipelineId == null) return;
    const reqOwner = owner;
    const reqRepo = repo;
    await pipelines.rerun(reqOwner, reqRepo, pipelineId, jobId);
    if (reqOwner !== owner || reqRepo !== repo || pipelineId !== runId) return;
    if (selectedJob?.id === jobId) await closeLog();
    await loadRun(reqOwner, reqRepo, pipelineId);
  }

  async function handleRerun(jobId: number) {
    try {
      await rerunJob(jobId);
    } catch (e: unknown) {
      error = toErrorMessage(e);
    }
  }

  async function handleApprove(jobId: number) {
    if (!selectedPipeline) return;
    try {
      const result = await pipelines.approve(owner, repo, selectedPipeline.id, jobId);
      if (!result.released && !approvedJobs.includes(jobId)) approvedJobs = [...approvedJobs, jobId];
      selectedPipeline = normalizePipelineDetail(await pipelines.get(owner, repo, selectedPipeline.id));
    } catch (e: unknown) {
      error = toErrorMessage(e);
    }
  }

  function viewJobLog(jobId: number) {
    if (selectedPipeline) void updateSelection({ run: selectedPipeline.id, job: jobId, failed: null });
  }

  async function loadJob(reqOwner: string, reqRepo: string, pipelineId: number, id: number) {
    const isCurrent = jobLatest.begin();
    jobLoadError = '';
    try {
      const job = await pipelines.job(reqOwner, reqRepo, pipelineId, id);
      if (isCurrent()) selectedJob = job;
    } catch (e: unknown) {
      if (!isCurrent()) return;
      jobLoadError = t('errors.load_log', { message: toErrorMessage(e) });
      selectedJob = { id, stage_id: 0, name: `Job #${id}`, status: 'error' };
    }
  }

  function closeLog() {
    return updateSelection({ job: null, failed: null }, true);
  }
</script>

<svelte:head>
  <title>{t('repo.tabs.pipelines')} · {owner}/{repo} · IronForge</title>
</svelte:head>

{#if isLoggedIn()}
  <div class="pipeline-actions">
    <button type="button" class="btn-primary" onclick={() => (showRunDialog = true)}>{t('pipeline.run.title')}</button>
  </div>
  {#if showRunDialog}
    <RunPipelineDialog {owner} {repo} defaultBranch={repoContext?.repoInfo?.default_branch}
      onClose={() => (showRunDialog = false)} onStarted={handleStarted} />
  {/if}
{/if}

{#if error}
  <ErrorBanner message={error} />
{/if}

{#if returnPull}
  <p><a href={`/${owner}/${repo}/pulls/${returnPull}`}>{t('pipeline.back_to_pull', { number: returnPull })}</a></p>
{/if}

{#if loading}
  <LoadingState />
{:else if pipelineList.length === 0 && requestedRun == null}
  <EmptyState title={t('pipeline.no_pipelines')} description={t('pipeline.hint', { file: t('pipeline.file') })} />
{:else}
  <div class="pipeline-layout">
    <!-- Pipeline list -->
    <div class="pipeline-list surface">
      <PipelineList pipelines={pipelineList} selectedId={selectedPipeline?.id} onSelect={selectPipeline} />
      <Pagination
        {total}
        page={currentPage}
        perPage={PER_PAGE}
        siblingCount={1}
        onPageChange={changePage}
      />
    </div>

    <!-- Pipeline detail -->
    <div class="pipeline-detail surface">
      {#if selectedPipeline}
        <PipelineDetailPanel
          {owner}
          {repo}
          pipeline={selectedPipeline}
          {approvedJobs}
          retrying={retrying === selectedPipeline.id}
          onRetry={handleRetry}
          onCancel={handleCancel}
          onOpenJobLog={viewJobLog}
          onPlayJob={handlePlay}
          onApproveJob={handleApprove}
          onRerunJob={handleRerun}
        />
      {:else}
        <p class="text-secondary">{t('pipeline.select_detail')}</p>
      {/if}
    </div>
  </div>
{/if}

<!-- Log Viewer Modal -->
{#if selectedJob}
  {#key selectedJob.id}
    <JobLogModal job={selectedJob} initialError={jobLoadError} onClose={closeLog}
      onRerun={!jobLoadError && isLoggedIn() && isFailed(selectedJob.status) ? rerunJob : undefined} />
  {/key}
{/if}

<style>
  .pipeline-actions { display: flex; justify-content: flex-end; margin-bottom: 16px; }
  .pipeline-layout {
    display: grid;
    grid-template-columns: 320px 1fr;
    gap: 24px;
  }
  @media (max-width: 900px) { .pipeline-layout { grid-template-columns: 1fr; } }

  .pipeline-list {
    overflow: hidden;
    display: flex;
    flex-direction: column;
  }

  .pipeline-list :global(.pagination) {
    padding: 10px 12px;
    border-top: 1px solid var(--border);
  }

  .pipeline-detail {
    padding: 24px;
  }

</style>
