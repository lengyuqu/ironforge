<script lang="ts">
  import { goto } from '$app/navigation';
  import { page } from '$app/state';
  import { authFormLink } from '$lib/utils/authReturn';
  import { getUser, isLoggedIn, isAdmin, logout } from '$lib/stores/auth.svelte';
  import { locale, createT, type Locale } from '$lib/i18n';
  import Dropdown from './Dropdown.svelte';
  import BrandMark from './BrandMark.svelte';
  import Icon from './Icon.svelte';
  import { getUnreadCount, refreshUnreadCount } from '$lib/stores/unread.svelte';

  const t = createT();

  let search = $state('');
  let unread = $derived(getUnreadCount());
  let pathname = $derived(page?.url?.pathname || '');

  // Switching forms from the navigation must keep the same destination.
  function authLink(form: '/login' | '/register') {
    return pathname === '/login' || pathname === '/register' ? authFormLink(form, page.url) : form;
  }

  function isActive(prefix: string): boolean {
    return pathname === prefix || pathname.startsWith(`${prefix}/`);
  }

  // Keep the unread badge fresh while signed in; the page also refreshes it.
  $effect(() => {
    if (!isLoggedIn()) return;
    void refreshUnreadCount(getUser()?.id);
    const timer = setInterval(() => void refreshUnreadCount(getUser()?.id), 60_000);
    return () => clearInterval(timer);
  });

  function handleLogout() {
    logout();
    // Use goto() so SvelteKit handles the transition (preserves history, runs page loaders).
    goto('/login');
  }

  function setLocale(newLocale: Locale) {
    locale.set(newLocale);
  }

  function performSearch() {
    const q = search.trim();
    if (!q) {
      goto('/search');
      return;
    }
    goto(`/search?q=${encodeURIComponent(q)}`);
  }

  function onSearchKeydown(e: KeyboardEvent) {
    if (e.key === 'Enter') {
      e.preventDefault();
      performSearch();
    }
    if (e.key === 'Escape') {
      search = '';
    }
  }
</script>

<nav class="navbar">
  <div class="navbar-inner">
    <div class="navbar-left">
      <a href="/" class="logo" aria-label="IronForge Home">
        <BrandMark size={28} />
        <span class="logo-text">IronForge</span>
      </a>

      <a href="/dashboard" class="nav-link" class:active={isActive('/dashboard')} aria-current={isActive('/dashboard') ? 'page' : undefined}>{t('nav.dashboard')}</a>
      <a href="/explore" class="nav-link" class:active={isActive('/explore')} aria-current={isActive('/explore') ? 'page' : undefined}>{t('nav.explore')}</a>
      <a href="/registry" class="nav-link" class:active={isActive('/registry')} aria-current={isActive('/registry') ? 'page' : undefined}>{t('nav.registry')}</a>
      <a href="/search" class="nav-link" class:active={isActive('/search')} aria-current={isActive('/search') ? 'page' : undefined}>{t('nav.search')}</a>
    </div>

    <div class="navbar-search">
      <Icon name="search" size={15} />
      <input
        type="search"
        class="search-input"
        bind:value={search}
        placeholder={t('nav.search_placeholder', 'Search or jump to...')}
        aria-label={t('nav.search')}
        onkeydown={onSearchKeydown}
      />
      <button class="search-btn" type="button" onclick={performSearch} aria-label={t('nav.search')}>
        {t('nav.search_go', 'Go')}
      </button>
    </div>

    <div class="navbar-right">
      {#if isLoggedIn()}
        <a
          href="/notifications"
          class="nav-link"
          class:active={isActive('/notifications')}
          aria-current={isActive('/notifications') ? 'page' : undefined}
          aria-label={unread > 0
            ? `${t('nav.notifications')} (${t('nav.unread_count', { count: unread })})`
            : undefined}
        >
          {t('nav.notifications')}
          {#if unread > 0}<span class="unread-badge" data-testid="unread-badge">{unread > 99 ? '99+' : unread}</span>{/if}
        </a>
        <a href="/orgs" class="nav-link" class:active={isActive('/orgs')} aria-current={isActive('/orgs') ? 'page' : undefined}>{t('nav.organizations')}</a>
        <a href="/imports" class="nav-link" class:active={isActive('/imports')} aria-current={isActive('/imports') ? 'page' : undefined}>{t('nav.imports', 'Imports')}</a>
      {/if}

      <div class="lang-menu-container">
        <Dropdown ariaLabel={t('nav.change_language', 'Change language')} triggerClass="lang-btn">
          {#snippet trigger()}
            {locale.value === 'zh-CN' ? t('nav.chinese', '中文') : t('nav.english', 'EN')}
          {/snippet}
          {#snippet menu(close)}
            <button onclick={() => { setLocale('en'); close(); }} class:active={locale.value === 'en'} role="menuitem">{t('nav.english', 'English')}</button>
            <button onclick={() => { setLocale('zh-CN'); close(); }} class:active={locale.value === 'zh-CN'} role="menuitem">{t('nav.chinese', '中文')}</button>
          {/snippet}
        </Dropdown>
      </div>

      {#if isLoggedIn()}
        <div class="user-menu-container">
          <Dropdown ariaLabel="User menu" triggerClass="user-btn">
            {#snippet trigger()}
              <div class="avatar" aria-hidden="true">
                {(getUser()?.username || '?')[0].toUpperCase()}
              </div>
              <span>{getUser()?.username}</span>
              <svg viewBox="0 0 16 16" width="12" height="12" fill="currentColor" aria-hidden="true">
                <path d="m4.427 7.427 3.396 3.396a.25.25 0 0 0 .354 0l3.396-3.396A.25.25 0 0 0 11.396 7H4.604a.25.25 0 0 0-.177.427z"/>
              </svg>
            {/snippet}
            {#snippet menu(close)}
              <a href="/dashboard" onclick={close} role="menuitem">{t('nav.dashboard')}</a>
              <a href="/notifications" onclick={close} role="menuitem">{t('nav.notifications')}</a>
              <a href="/orgs" onclick={close} role="menuitem">{t('nav.organizations')}</a>
              <a href="/imports" onclick={close} role="menuitem">{t('nav.imports', 'Imports')}</a>
              <a href="/settings/security" onclick={close} role="menuitem">{t('nav.security', 'Security')}</a>
              <a href="/settings/ssh-keys" onclick={close} role="menuitem">{t('nav.ssh_keys', 'SSH keys')}</a>
              <a href="/settings/tokens" onclick={close} role="menuitem">{t('nav.access_tokens', 'Access tokens')}</a>
              <a href="/settings/credentials" onclick={close} role="menuitem">{t('nav.remote_credentials', 'Remote credentials')}</a>
              {#if isAdmin()}
                <a href="/admin" class="admin-link" onclick={close} role="menuitem">{t('nav.admin_panel')}</a>
              {/if}
              <button onclick={() => { handleLogout(); close(); }} role="menuitem">{t('nav.sign_out')}</button>
            {/snippet}
          </Dropdown>
        </div>
      {:else}
        <a href={authLink('/register')} class="btn-outline">{t('nav.sign_up')}</a>
        <a href={authLink('/login')} class="btn-outline">{t('nav.sign_in')}</a>
      {/if}
    </div>
  </div>
</nav>

<style>
  .navbar {
    position: sticky;
    top: 0;
    z-index: var(--z-nav);
    background: color-mix(in srgb, var(--bg-secondary) 92%, transparent 8%);
    backdrop-filter: blur(10px);
    border-bottom: 1px solid var(--border);
    box-shadow: 0 2px 8px rgba(0, 0, 0, 0.18);
  }

  .navbar-inner {
    max-width: min(1280px, calc(100vw - 32px));
    margin: 0 auto;
    display: grid;
    grid-template-columns: max-content minmax(0, 1fr) max-content;
    align-items: center;
    gap: 12px;
    padding: 10px 0;
    height: 62px;
  }

  .navbar-left,
  .navbar-right {
    display: flex;
    align-items: center;
    gap: 12px;
  }

  .navbar-left {
    min-width: 0;
    justify-self: start;
  }

  .navbar-right {
    justify-self: end;
    min-width: 0;
  }

  .logo {
    display: inline-flex;
    align-items: center;
    gap: 10px;
    color: var(--text-primary);
    text-decoration: none;
    font-weight: 600;
  }

  .logo:hover {
    text-decoration: none;
  }

  .logo-text {
    font-size: 17px;
    letter-spacing: -0.2px;
  }

  .nav-link {
    color: var(--text-secondary);
    text-decoration: none;
    font-size: 14px;
    font-weight: 500;
    padding: 5px 8px;
    border-radius: 6px;
    line-height: 1.2;
  }

  .unread-badge {
    display: inline-block;
    min-width: 1.2em;
    padding: 0 0.4em;
    margin-left: 0.3em;
    border-radius: 999px;
    background: var(--accent);
    color: var(--text-on-accent);
    font-size: 0.7rem;
    font-weight: 700;
    line-height: 1.5;
    text-align: center;
  }

  .nav-link:hover {
    color: var(--text-primary);
    background: var(--bg-hover);
    text-decoration: none;
  }

  .nav-link.active {
    color: var(--text-primary);
    background: var(--bg-tertiary);
    font-weight: 600;
  }

  .navbar-search {
    height: 36px;
    display: inline-flex;
    align-items: center;
    gap: 8px;
    width: 100%;
    min-width: 0;
    max-width: 520px;
    justify-self: center;
    padding: 0 10px;
    background: var(--bg-primary);
    border: 1px solid var(--border);
    border-radius: 6px;
    color: var(--text-secondary);
  }

  .search-input {
    width: 100%;
    min-width: 0;
    border: 0;
    background: transparent;
    padding: 4px 0;
    color: var(--text-primary);
  }

  .search-input:focus {
    border: 0;
    outline: none;
    box-shadow: none;
  }

  .search-btn {
    border: 0;
    background: transparent;
    color: var(--text-secondary);
    padding: 0;
    font-size: 12px;
    font-weight: 600;
    cursor: pointer;
    /* The input is flex-basis 100%, so it used to squeeze this button down to
       its min-content width. CJK text may break between any two characters, so
       min-content for "搜索" is one character: the label wrapped to two lines
       and grew the box. Keep the button at its natural width and let the input
       absorb the shrinking instead. */
    flex: 0 0 auto;
    white-space: nowrap;
  }

  .search-btn:hover {
    color: var(--text-primary);
  }

  :global(.user-btn) {
    display: inline-flex;
    align-items: center;
    gap: 8px;
    background: none;
    border: 1px solid var(--border);
    border-radius: var(--radius);
    padding: 4px 10px;
    color: var(--text-primary);
    font-size: 13px;
  }

  :global(.user-btn:hover) {
    background: var(--bg-hover);
  }

  .avatar {
    width: 24px;
    height: 24px;
    border-radius: 50%;
    background: var(--accent);
    color: var(--text-on-accent);
    display: inline-flex;
    align-items: center;
    justify-content: center;
    font-size: 12px;
    font-weight: 700;
    line-height: 1;
  }

  .lang-menu-container :global(.lang-btn) {
    border: 1px solid var(--border);
    border-radius: var(--radius);
    padding: 4px 10px;
    color: var(--text-primary);
    font-size: 13px;
    font-weight: 500;
    background: transparent;
  }

  .lang-menu-container :global(.lang-btn:hover) {
    background: var(--bg-hover);
  }

  @media (max-width: 1200px) {
    .navbar-inner {
      grid-template-columns: max-content minmax(0, 1fr);
      grid-template-areas:
        "left search"
        "right right";
      height: auto;
      row-gap: 8px;
      padding: 10px 0;
    }

    .navbar-left { grid-area: left; }
    .navbar-search { grid-area: search; max-width: none; }
    .navbar-right { grid-area: right; justify-self: end; }
  }

  @media (max-width: 900px) {
    .navbar-inner {
      grid-template-columns: minmax(0, 1fr);
      grid-template-areas:
        "left"
        "search"
        "right";
    }

    .navbar-left,
    .navbar-right {
      flex-wrap: wrap;
      gap: 8px;
    }

    .navbar-left {
      gap: 8px;
    }

    /* Let the input give up space before the button does; 180px is the floor
       it keeps on a phone-width screen, below which it would be unusable. */
    .search-input {
      flex: 1 1 auto;
      min-width: 0;
    }
  }
</style>
