import { useState, type ReactNode } from 'react'
import { useQuery } from '@tanstack/react-query'
import { Link, useRouterState } from '@tanstack/react-router'
import { AnimatePresence, motion } from 'motion/react'
import { ClapperboardIcon, LogOutIcon, MessageIcon, MenuIcon, XIcon, SearchIcon } from './Icons'
import { IS_MAC, openCommandPalette } from './CommandPalette'
import { NAV_GROUPS, type NavItem } from './nav'
import { Button } from './Button'
import { ThemeMenu } from './ThemeMenu'
import { fetchMediaRequests, type SessionUserInfo } from '../lib/api'
import { useLogout } from '../lib/hooks'
import { BrandMark } from './BrandMark'

/** Every page mounts its own shell, so the menu position is kept here between pages. */
let navScrollTop = 0

function restoreNavScroll(el: HTMLElement | null) {
  if (!el) return
  el.scrollTop = navScrollTop
  el.querySelector('[aria-current="page"]')?.scrollIntoView({ block: 'nearest' })
}

export function AppShell({
  user,
  title,
  subtitle,
  headerActions,
  fill,
  children,
}: {
  user: SessionUserInfo
  title: string
  subtitle?: string
  headerActions?: ReactNode
  /** Size the page to exactly one viewport, so the content can pin itself to the bottom. */
  fill?: boolean
  children: ReactNode
}) {
  const pathname = useRouterState({ select: (s) => s.location.pathname })
  const [mobileOpen, setMobileOpen] = useState(false)
  const logoutMutation = useLogout()
  const undecided = useQuery({
    queryKey: ['requests', 'undecided'],
    queryFn: async () => (await fetchMediaRequests({ page: 1, pageSize: 1, status: 'pending' })).counts.pending,
    refetchInterval: 60_000,
    staleTime: 30_000,
  })

  const sidebarContent = (
    <div className="flex h-full flex-col gap-4 p-4">
      <div className="flex min-h-0 flex-1 flex-col gap-6">
        <div className="flex shrink-0 items-center gap-1.5 pl-2 pt-1">
          <div className="mr-auto flex items-center gap-2.5">
            <BrandMark />
            <div>
              <p className="text-sm font-semibold tracking-tight">Meridian</p>
              <p className="text-[11px]" style={{ color: 'var(--mrd-text-tertiary)' }}>
                私有媒体中枢
              </p>
            </div>
          </div>
          <Link
            to="/assistant"
            onClick={() => setMobileOpen(false)}
            className="flex shrink-0 items-center gap-1 rounded-full px-2.5 py-1.5 text-xs font-medium transition-transform hover:scale-[1.04]"
            style={
              pathname.startsWith('/assistant')
                ? { backgroundColor: 'var(--mrd-accent)', color: '#fff' }
                : { backgroundColor: 'var(--mrd-accent-soft)', color: 'var(--mrd-accent)' }
            }
          >
            <MessageIcon size={14} />
            助手
          </Link>
          <button
            type="button"
            onClick={() => setMobileOpen(false)}
            className="cursor-pointer rounded-lg p-1.5 lg:hidden"
            aria-label="关闭侧边栏"
          >
            <XIcon size={16} />
          </button>
        </div>

        <div className="shrink-0 space-y-2.5">
          <button
            type="button"
            onClick={() => {
              setMobileOpen(false)
              openCommandPalette()
            }}
            className="flex h-9 w-full cursor-pointer items-center gap-2 rounded-xl px-3 text-xs"
            style={{ backgroundColor: 'var(--mrd-bg-subtle)', color: 'var(--mrd-text-tertiary)' }}
          >
            <SearchIcon size={14} />
            搜索
            <kbd className="ml-auto hidden font-sans text-[11px] lg:block">{IS_MAC ? '⌘K' : 'Ctrl K'}</kbd>
          </button>
          <Link
            to="/cinema"
            onClick={() => setMobileOpen(false)}
            className="group flex shrink-0 items-center justify-between rounded-2xl border px-3.5 py-2.5 transition-all hover:scale-[1.01]"
            style={{
              backgroundColor: 'var(--mrd-accent-soft)',
              borderColor: 'var(--mrd-accent-soft)',
              color: 'var(--mrd-accent)',
            }}
          >
            <div className="flex items-center gap-2.5">
              <ClapperboardIcon size={18} />
              <div>
                <p className="text-xs font-semibold leading-tight">进入内置影院</p>
                <p className="text-[10px] opacity-80">海报墙与在线观影</p>
              </div>
            </div>
            <span className="text-xs transition-transform group-hover:translate-x-0.5">→</span>
          </Link>
        </div>

        <nav
          aria-label="主导航"
          ref={restoreNavScroll}
          onScroll={(e) => {
            navScrollTop = e.currentTarget.scrollTop
          }}
          className="-mx-1 min-h-0 flex-1 space-y-5 overflow-y-auto px-1"
        >
          {NAV_GROUPS.map((group) => (
            <NavGroup
              key={group.label}
              {...group}
              badges={{ '/requests': undecided.data }}
              pathname={pathname}
              onNavigate={() => setMobileOpen(false)} />
          ))}
        </nav>
      </div>

      <div
        className="flex shrink-0 items-center gap-2.5 rounded-2xl p-2 pl-2.5"
        style={{ backgroundColor: 'var(--mrd-bg-subtle)' }}
      >
        <span
          aria-hidden
          className="grid h-8 w-8 shrink-0 place-items-center rounded-full text-xs font-semibold uppercase"
          style={{ backgroundColor: 'var(--mrd-accent-soft)', color: 'var(--mrd-accent)' }}
        >
          {user.username.slice(0, 1)}
        </span>
        <div className="mr-auto min-w-0">
          <p className="truncate text-xs font-semibold">{user.username}</p>
          <p className="truncate text-[11px]" style={{ color: 'var(--mrd-text-tertiary)' }}>
            {user.role_label}
          </p>
        </div>
        <div className="flex shrink-0">
          <ThemeMenu side="top" />
          <Button
            variant="ghost"
            size="icon"
            aria-label="退出登录"
            title="退出登录"
            disabled={logoutMutation.isPending}
            onClick={() => logoutMutation.mutate()}
          >
            <LogOutIcon size={16} />
          </Button>
        </div>
      </div>
    </div>
  )

  return (
    <div className="relative flex min-h-screen">
      <div className="mrd-ambient-bg" />

      {/* Desktop Sticky Liquid Glass Sidebar */}
      <aside className="hidden w-64 shrink-0 p-4 pr-0 lg:block">
        <div className="mrd-glass sticky top-4 h-[calc(100vh-2rem)] rounded-[24px]">
          {sidebarContent}
        </div>
      </aside>

      {/* Mobile Drawer Sidebar */}
      <AnimatePresence>
        {mobileOpen && (
          <motion.div
            initial={{ opacity: 0 }}
            animate={{ opacity: 1 }}
            exit={{ opacity: 0 }}
            className="fixed inset-0 z-50 flex bg-black/50 backdrop-blur-sm lg:hidden"
            onClick={() => setMobileOpen(false)}
          >
            <motion.aside
              initial={{ x: -270 }}
              animate={{ x: 0 }}
              exit={{ x: -270 }}
              transition={{ type: 'spring', stiffness: 360, damping: 32 }}
              onClick={(e) => e.stopPropagation()}
              className="mrd-glass h-full w-68 rounded-r-[24px]"
            >
              {sidebarContent}
            </motion.aside>
          </motion.div>
        )}
      </AnimatePresence>

      {/* Main Content Area */}
      <div
        className={`flex min-w-0 flex-1 flex-col px-4 pt-4 sm:px-7 ${
          fill ? 'h-dvh pb-[max(1rem,env(safe-area-inset-bottom))]' : 'pb-12'
        }`}
      >
        <header className="mrd-glass sticky top-4 z-30 flex min-h-15 flex-wrap items-center justify-between gap-x-3 gap-y-2 rounded-2xl px-3 py-2.5 sm:pl-6 sm:pr-3">
          <div className="flex min-w-0 items-center gap-3">
            <button
              type="button"
              onClick={() => setMobileOpen(true)}
              className="shrink-0 cursor-pointer rounded-xl p-2 lg:hidden"
              style={{ backgroundColor: 'var(--mrd-bg-subtle)' }}
              aria-label="打开菜单"
            >
              <MenuIcon size={18} />
            </button>
            <div className="min-w-0 wrap-anywhere">
              <h1 className="text-base font-semibold tracking-tight sm:text-lg">{title}</h1>
              {subtitle ? (
                <p className="text-xs" style={{ color: 'var(--mrd-text-tertiary)' }}>
                  {subtitle}
                </p>
              ) : null}
            </div>
          </div>

          {headerActions ? <div className="flex flex-wrap items-center gap-2">{headerActions}</div> : null}
        </header>

        <main className={`mrd-rise mt-5 min-w-0 flex-1 ${fill ? 'flex min-h-0 flex-col' : ''}`}>{children}</main>
      </div>
    </div>
  )
}

function NavGroup({
  label,
  items,
  badges,
  pathname,
  onNavigate,
}: {
  label: string
  items: NavItem[]
  /** How much waits on a page. */
  badges: Partial<Record<NavItem['to'], number>>
  pathname: string
  onNavigate: () => void
}) {
  return (
    <div>
      <p
        className="mb-1.5 px-2.5 text-[10px] font-semibold uppercase tracking-wider"
        style={{ color: 'var(--mrd-text-tertiary)' }}
      >
        {label}
      </p>
      <div className="space-y-1">
        {items.map((item) => {
          const active = item.to === '/' ? pathname === '/' : pathname.startsWith(item.to)
          return (
            <Link
              key={item.to}
              to={item.to}
              onClick={onNavigate}
              className="group relative flex items-center gap-2.5 rounded-xl px-3 py-2 text-xs font-medium"
              style={{ color: active ? 'var(--mrd-accent)' : 'var(--mrd-text-secondary)' }}
            >
              {active && (
                <span
                  className="mrd-nav-pill absolute inset-0 rounded-xl"
                  style={{ backgroundColor: 'var(--mrd-accent-soft)' }}
                />
              )}
              <span className="relative shrink-0 transition-transform duration-300 ease-[var(--mrd-ease-spring)] motion-safe:group-hover:scale-115">
                {item.icon}
              </span>
              <span className="relative truncate">{item.label}</span>
              {badges[item.to] ? (
                <span
                  className="relative ml-auto rounded-full px-1.5 py-px text-[10px] font-semibold tabular-nums text-white"
                  style={{ backgroundColor: 'var(--mrd-accent)' }}
                >
                  {badges[item.to]}
                </span>
              ) : null}
            </Link>
          )
        })}
      </div>
    </div>
  )
}
