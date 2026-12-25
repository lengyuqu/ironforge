<script lang="ts">
  import { createT } from '$lib/i18n';
  import { getUser, isLoggedIn } from '$lib/stores/auth.svelte';
  import { getRepoContext } from '$lib/stores/repoContext.svelte';
  import { repos } from '$lib/api/client.svelte';
  import { goto } from '$app/navigation';
  import CloneModal from '$lib/components/CloneModal.svelte';
  import Icon from '$lib/components/Icon.svelte';
  import { toast } from '$lib/components/toast.svelte';

  const t = createT();
  const repoContext = getRepoContext();

  interface Props {
    owner: string;
    repo: string;
    starsCount?: number;
    defaultBranch?: string;
    selectedRef?: string;
  }

  let { owner, repo, starsCount = 0, defaultBranch, selectedRef }: Props = $props();

  type WatchState = 'not_watching' | 'watching' | 'ignoring';

  // Action button states
  let starred = $state(false);
  let starring = $state(false);
  let watchState = $state<WatchState>('not_watching');
  let changingWatch = $state(false);
  let forking = $state(false);
  let starsLocalCount = $state(0);
  let archiveRef = $state('main');
  let showClone = $state(false);

  // Bookkeeping for the async state load. A load remembers the repository it was
  // started for and, per field, the action version at that moment; it may only
  // write when both still match. Otherwise a slow response would either undo a
  // click the viewer made in the meantime or leak the previous repository's
  // state into the one now on screen. Plain (non-reactive) values: they exist to
  // be compared when a response lands, not to drive renders.
  // Empty until the first load runs, so the initial value never has to capture
  // props (and the "switched repositories" branch is skipped on first run).
  let stateScope = '';
  let starVersion = 0;
  let watchVersion = 0;
  let forkVersion = 0;

  let currentUsername = $derived(getUser()?.username || '');
  let isOwnRepo = $derived(Boolean(currentUsername) && currentUsername === owner);
  let repoHref = $derived(`/${encodeURIComponent(owner)}/${encodeURIComponent(repo)}`);

  // Sync when prop changes
  $effect(() => {
    starsLocalCount = starsCount;
    if (!isLoggedIn()) {
      starred = false;
      starring = false;
      starVersion += 1;
      watchState = 'not_watching';
      changingWatch = false;
      watchVersion += 1;
      forking = false;
      forkVersion += 1;
    }
  });

  function handleCloneClick() {
    showClone = !showClone;
  }

  // Check auth and load initial states
  $effect(() => {
    const scope = `${owner}/${repo}`;
    if (scope !== stateScope) {
      if (stateScope !== '') {
        // Switching repositories: drop what the old one showed and invalidate
        // any load still in flight for it.
        starVersion += 1;
        watchVersion += 1;
        starred = false;
        starring = false;
        watchState = 'not_watching';
        changingWatch = false;
        forking = false;
        forkVersion += 1;
      }
      stateScope = scope;
    }
    if (isLoggedIn()) {
      loadStates();
    }
  });

  $effect(() => {
    archiveRef = defaultBranch || 'main';
    if (!defaultBranch) {
      loadArchiveRef();
    }
  });

  async function loadArchiveRef() {
    const expectedOwner = owner;
    const expectedRepo = repo;
    try {
      const repoInfo = await repos.get(expectedOwner, expectedRepo);
      if (owner === expectedOwner && repo === expectedRepo && repoInfo.default_branch) {
        archiveRef = repoInfo.default_branch;
      }
    } catch {
      archiveRef = defaultBranch || 'main';
    }
  }

  async function loadStates() {
    const scope = `${owner}/${repo}`;
    const starTicket = starVersion;
    const watchTicket = watchVersion;
    // Each field is guarded on its own so a star click does not also discard a
    // watch answer that is still useful.
    const starIsCurrent = () => starTicket === starVersion && scope === `${owner}/${repo}`;
    const watchIsCurrent = () => watchTicket === watchVersion && scope === `${owner}/${repo}`;

    await Promise.all([
      repos
        .starred(owner, repo)
        .then((res) => {
          if (starIsCurrent()) starred = res.starred;
        })
        .catch(() => {
          if (starIsCurrent()) starred = false;
        }),
      repos
        .watchStatus(owner, repo)
        .then((res) => {
          if (watchIsCurrent()) {
            watchState = res.watch_state === 'watching' || res.watch_state === 'ignoring'
              ? res.watch_state
              : 'not_watching';
          }
        })
        .catch(() => {
          if (watchIsCurrent()) watchState = 'not_watching';
        }),
    ]);
  }

  async function toggleStar() {
    if (!isLoggedIn() || starring) return;

    // A load that started before this click must not write its stale answer.
    const version = ++starVersion;

    // The answer belongs to the repository that was on screen when it was asked
    // for; if the header moved on, drop it instead of writing it to the new one.
    const scope = `${owner}/${repo}`;
    const isCurrent = () => version === starVersion && scope === `${owner}/${repo}`;

    const prevStarred = starred;
    const prevCount = starsLocalCount;

    // Optimistic update
    starring = true;
    starred = !starred;
    starsLocalCount = Math.max(0, prevCount + (starred ? 1 : -1));

    try {
      // Another tab or the CLI may already have applied this action.
      const res = prevStarred ? await repos.unstar(owner, repo) : await repos.star(owner, repo);
      if (!isCurrent()) return;
      starred = res.starred;
      starsLocalCount = Math.max(0, prevCount + Number(starred) - Number(prevStarred));
      repoContext?.onStarChange();
    } catch (e: unknown) {
      if (!isCurrent()) return;
      // Revert on error and show feedback
      starred = prevStarred;
      starsLocalCount = prevCount;
      const msg = e instanceof Error ? e.message : String(e);
      toast.error(t('repo.star_failed', 'Failed to update star') + ': ' + msg);
    } finally {
      if (isCurrent()) starring = false;
    }
  }

  async function cycleWatch() {
    if (!isLoggedIn() || changingWatch) return;

    // Same guards as toggleStar, for the watch field only.
    const version = ++watchVersion;

    const scope = `${owner}/${repo}`;
    const isCurrent = () => version === watchVersion && scope === `${owner}/${repo}`;

    const states: WatchState[] = ['not_watching', 'watching', 'ignoring'];
    const currentIndex = states.indexOf(watchState);
    const nextState = states[(currentIndex + 1) % states.length];
    const prevState = watchState;

    // Optimistic update
    changingWatch = true;
    watchState = nextState;

    try {
      if (nextState === 'not_watching') {
        await repos.unwatch(owner, repo);
      } else {
        await repos.watch(owner, repo, nextState);
      }
      if (isCurrent()) repoContext?.onWatchChange();
    } catch (e: unknown) {
      if (!isCurrent()) return;
      // Revert on error and show feedback
      watchState = prevState;
      const msg = e instanceof Error ? e.message : String(e);
      toast.error(t('repo.watch_failed', 'Failed to update watch status') + ': ' + msg);
    } finally {
      if (isCurrent()) changingWatch = false;
    }
  }

  async function handleFork() {
    if (forking) return;
    if (!isLoggedIn()) {
      toast.warning(t('repo.fork.login_required'));
      return;
    }

    if (isOwnRepo) {
      toast.warning(t('repo.fork.own_repo'));
      return;
    }

    forking = true;
    const version = ++forkVersion;
    const scope = repoHref;
    const isCurrent = () => version === forkVersion && scope === repoHref;

    try {
      const result = await repos.fork(owner, repo);
      if (!isCurrent()) return;
      const forkOwner = getUser()?.username;
      const forkName = result?.name || repo;
      toast.success(t('repo.fork.success'));
      if (forkOwner) {
        await goto(`/${encodeURIComponent(forkOwner)}/${encodeURIComponent(forkName)}`);
      }
    } catch (e: unknown) {
      if (!isCurrent()) return;
      const msg = e instanceof Error ? e.message : String(e);
      toast.error(t('repo.fork.failed') + ': ' + msg);
    } finally {
      if (isCurrent()) forking = false;
    }
  }

  function getForkTitle() {
    if (!isLoggedIn()) return t('repo.fork.login_title');
    if (isOwnRepo) return t('repo.fork.own_repo');
    return forking ? t('repo.forking') : t('repo.fork.label');
  }

  function getWatchLabel() {
    switch (watchState) {
      case 'watching':
        return t('repo.watching');
      case 'ignoring':
        return t('repo.ignoring');
      default:
        return t('repo.watch');
    }
  }
</script>

<div class="repo-actions">
  <div class="action-group">
    <button
      class="action-toggle action-btn btn btn-outline btn-sm"
      class:starred={starred}
      disabled={!isLoggedIn() || starring}
      onclick={toggleStar}
      aria-pressed={starred}
      title={isLoggedIn() ? (starred ? t('repo.unstar') : t('repo.star')) : t('repo.login_to_star')}
      aria-label={isLoggedIn() ? (starred ? t('repo.unstar') : t('repo.star')) : t('repo.login_to_star')}
    >
      <span class="star-icon" data-starred={starred ? 'true' : 'false'} aria-hidden="true">
        <Icon name={starred ? 'star-filled' : 'star'} size={15} />
      </span>
    </button>
    <a class="count action-link action-btn btn btn-outline btn-sm"
      href={`${repoHref}/stars`}
      aria-label={t('repo.stargazers_count', { count: starsLocalCount })}
      title={t('repo.stargazers')}>{starsLocalCount}</a>
  </div>

  <div class="action-group">
    <button
      class="action-toggle action-btn btn btn-outline btn-sm"
      class:watching={watchState !== 'not_watching'}
      class:ignoring={watchState === 'ignoring'}
      disabled={!isLoggedIn() || changingWatch}
      onclick={cycleWatch}
      title={isLoggedIn() ? getWatchLabel() : t('repo.login_to_watch')}
      aria-label={isLoggedIn() ? getWatchLabel() : t('repo.login_to_watch')}
    >
      <span class="watch-icon" aria-hidden="true">
        <Icon name={watchState === 'ignoring' ? 'eye-off' : 'eye'} size={15} />
      </span>
      <span class="label">{getWatchLabel()}</span>
    </button>
    <a class="action-link action-btn btn btn-outline btn-sm" href={`${repoHref}/watchers`}>
      {t('repo.watchers')}
    </a>
  </div>

  <div class="action-group">
    <button
      class="action-toggle action-btn btn btn-outline btn-sm fork-btn"
      class:loading={forking}
      class:disabled={!isLoggedIn() || isOwnRepo}
      onclick={handleFork}
      disabled={forking || !isLoggedIn()}
      title={getForkTitle()}
      aria-label={getForkTitle()}
    >
      <span class="fork-icon" aria-hidden="true"><Icon name="git-fork" size={15} /></span>
      <span class="label">{forking ? t('repo.forking') : t('repo.fork.label')}</span>
    </button>
    <a class="action-link action-btn btn btn-outline btn-sm" href={`${repoHref}/forks`}>
      {t('repo.forks')}
    </a>
  </div>

  <div class="clone-area">
    <button
      class="btn-code btn"
      onclick={handleCloneClick}
      aria-haspopup="true"
      aria-expanded={showClone}
      aria-controls="clone-dropdown"
      aria-label={t('repo.clone_title')}
    >
      <span class="code-icon" aria-hidden="true"><Icon name="code" size={15} /></span>
      <span class="label">{t('repo.code')}</span>
      <span class="caret" aria-hidden="true"><Icon name="chevron-down" size={13} /></span>
    </button>
    <CloneModal owner={owner} repo={repo} archiveRef={selectedRef || archiveRef} open={showClone} onClose={() => (showClone = false)} />
  </div>
</div>

<style>
  .repo-actions {
    display: flex;
    gap: 8px;
    align-items: center;
    flex-wrap: wrap;
  }

  .action-btn {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    line-height: 1.2;
    white-space: nowrap;
  }

  .action-btn.disabled {
    opacity: 0.6;
    cursor: not-allowed;
  }

  .action-btn.starred {
    background: var(--accent-subtle);
    border-color: var(--accent);
    color: var(--accent);
  }

  .action-btn.watching {
    background: var(--accent-subtle);
    border-color: var(--accent);
    color: var(--accent);
  }

  .action-btn.ignoring {
    background: var(--bg-secondary);
    border-color: var(--border);
    color: var(--text-muted);
  }

  .fork-btn.loading {
    opacity: 0.8;
    cursor: wait;
  }

  .star-icon,
  .watch-icon,
  .fork-icon,
  .code-icon,
  .caret {
    display: inline-flex;
    align-items: center;
  }

  .action-group {
    display: inline-flex;
    align-items: stretch;
  }

  .action-toggle {
    border-start-end-radius: 0;
    border-end-end-radius: 0;
  }

  .action-link {
    justify-content: center;
    border-inline-start: 0;
    border-start-start-radius: 0;
    border-end-start-radius: 0;
  }

  .label {
    white-space: nowrap;
  }

  /* Clone button — GitHub style */
  .clone-area {
    position: relative;
  }

  .btn-code {
    display: flex;
    align-items: center;
    gap: 6px;
    padding: 5px 14px;
    background: var(--green-dim);
    color: var(--text-on-accent);
    border: 1px solid var(--green-dim);
    border-radius: var(--radius);
    font-size: 14px;
    font-weight: 600;
    cursor: pointer;
    line-height: 20px;
  }
  .btn-code:hover {
    background: var(--green);
    border-color: var(--green);
  }

  .caret {
    margin-left: 2px;
    opacity: 0.85;
  }

  @media (max-width: 600px) {
    .repo-actions {
      width: 100%;
      justify-content: flex-start;
    }

    .action-btn {
      padding: 5px 10px;
      font-size: 13px;
    }
  }
</style>
