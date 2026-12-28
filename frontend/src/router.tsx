import type { ReactNode } from 'react'
import { useQuery } from '@tanstack/react-query'
import {
  Navigate,
  Outlet,
  createRootRoute,
  createRoute,
  createRouter,
  lazyRouteComponent,
  type RouteComponent,
} from '@tanstack/react-router'
import { fetchMe, fetchSystemHealth, type FsSourceType, type SessionUserInfo } from './lib/api'
import { CommandPalette } from './components/CommandPalette'

// One chunk per page; the router waits for it before it swaps pages.
const AutomationPage = lazyRouteComponent(() => import('./pages/AutomationPage'), 'AutomationPage')
const TasksPage = lazyRouteComponent(() => import('./pages/TasksPage'), 'TasksPage')
const AssistantPage = lazyRouteComponent(() => import('./pages/AssistantPage'), 'AssistantPage')
const CinemaCollectionPage = lazyRouteComponent(() => import('./pages/CinemaCollectionPage'), 'CinemaCollectionPage')
const CinemaDetailPage = lazyRouteComponent(() => import('./pages/CinemaDetailPage'), 'CinemaDetailPage')
const CinemaPage = lazyRouteComponent(() => import('./pages/CinemaPage'), 'CinemaPage')
const DiscoverPage = lazyRouteComponent(() => import('./pages/DiscoverPage'), 'DiscoverPage')
const DoctorPage = lazyRouteComponent(() => import('./pages/DoctorPage'), 'DoctorPage')
const FilesPage = lazyRouteComponent(() => import('./pages/FilesPage'), 'FilesPage')
const LibrariesPage = lazyRouteComponent(() => import('./pages/LibrariesPage'), 'LibrariesPage')
const LibraryPreviewPage = lazyRouteComponent(() => import('./pages/LibraryPreviewPage'), 'LibraryPreviewPage')
const LoginPage = lazyRouteComponent(() => import('./pages/LoginPage'), 'LoginPage')
const OrganizePage = lazyRouteComponent(() => import('./pages/OrganizePage'), 'OrganizePage')
const NowPlayingPage = lazyRouteComponent(() => import('./pages/NowPlayingPage'), 'NowPlayingPage')
const OverviewPage = lazyRouteComponent(() => import('./pages/OverviewPage'), 'OverviewPage')
const PluginsPage = lazyRouteComponent(() => import('./pages/PluginsPage'), 'PluginsPage')
const PresetsPage = lazyRouteComponent(() => import('./pages/PresetsPage'), 'PresetsPage')
const RequestsPage = lazyRouteComponent(() => import('./pages/RequestsPage'), 'RequestsPage')
const SettingsPage = lazyRouteComponent(() => import('./pages/SettingsPage'), 'SettingsPage')
const SetupWizardPage = lazyRouteComponent(() => import('./pages/SetupWizardPage'), 'SetupWizardPage')
const StoragePage = lazyRouteComponent(() => import('./pages/StoragePage'), 'StoragePage')
const UsersPage = lazyRouteComponent(() => import('./pages/UsersPage'), 'UsersPage')
const WorkflowEditorPage = lazyRouteComponent(() => import('./pages/WorkflowEditorPage'), 'WorkflowEditorPage')

/** Lets the router load the pages a route renders behind its guard ahead of time. */
function withPage(component: () => ReactNode, page: { preload?: () => Promise<void> | undefined }) {
  return Object.assign(component, {
    preload: async () => {
      await page.preload?.()
    },
  }) as unknown as RouteComponent
}

function LoadingSplash() {
  return (
    <div className="relative flex min-h-screen items-center justify-center p-6">
      <div className="mrd-ambient-bg" />
      <div className="mrd-glass rounded-3xl px-7 py-5 text-center">
        <p className="text-sm font-medium">正在连接 Meridian 服务…</p>
      </div>
    </div>
  )
}

function RootLayout() {
  return <Outlet />
}

function RequireAuth({
  adminOnly = false,
  requestersToo = false,
  render,
}: {
  adminOnly?: boolean
  /** Also open to people allowed to request titles. */
  requestersToo?: boolean
  render: (user: SessionUserInfo) => ReactNode
}) {
  const health = useQuery({
    queryKey: ['system', 'health'],
    queryFn: fetchSystemHealth,
    retry: 1,
  })
  const me = useQuery({
    queryKey: ['auth', 'me'],
    queryFn: fetchMe,
    enabled: health.data?.initialized === true,
    retry: false,
  })

  if (health.isLoading) return <LoadingSplash />
  if (health.data && !health.data.initialized) {
    return <Navigate to="/setup" replace />
  }
  if (me.isLoading) return <LoadingSplash />
  if (me.isError || !me.data) {
    return <Navigate to="/login" replace />
  }
  if (adminOnly && me.data.role !== 'super_admin' && !(requestersToo && me.data.can_request)) {
    return <Navigate to="/cinema" replace />
  }
  return (
    <>
      {render(me.data)}
      <CommandPalette user={me.data} />
    </>
  )
}

function SetupRouteGuard() {
  const health = useQuery({
    queryKey: ['system', 'health'],
    queryFn: fetchSystemHealth,
    retry: 1,
  })
  const me = useQuery({
    queryKey: ['auth', 'me'],
    queryFn: fetchMe,
    enabled: health.data?.initialized === true,
    retry: false,
  })

  if (health.isLoading) return <LoadingSplash />
  if (health.data?.initialized) {
    if (me.isLoading) return <LoadingSplash />
    const target = me.data ? (me.data.role === 'super_admin' ? '/' : '/cinema') : '/login'
    return <Navigate to={target} replace />
  }
  return <SetupWizardPage />
}

function LoginRouteGuard() {
  const health = useQuery({
    queryKey: ['system', 'health'],
    queryFn: fetchSystemHealth,
    retry: 1,
  })
  const me = useQuery({
    queryKey: ['auth', 'me'],
    queryFn: fetchMe,
    enabled: health.data?.initialized === true,
    retry: false,
  })

  if (health.isLoading) return <LoadingSplash />
  if (health.data && !health.data.initialized) {
    return <Navigate to="/setup" replace />
  }
  if (me.isLoading) return <LoadingSplash />
  if (me.data) {
    return <Navigate to={me.data.role === 'super_admin' ? '/' : '/cinema'} replace />
  }
  return <LoginPage />
}

const rootRoute = createRootRoute({
  component: RootLayout,
})

const indexRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/',
  component: withPage(() => <RequireAuth adminOnly render={(user) => <OverviewPage user={user} />} />, OverviewPage),
})

const assistantRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/assistant',
  validateSearch: (search: Record<string, unknown>): { s?: string; popup?: boolean } => ({
    s: typeof search.s === 'string' && search.s ? search.s : undefined,
    popup: search.popup === true || search.popup === 1 || search.popup === '1' ? true : undefined,
  }),
  component: withPage(() => {
    const { s, popup } = assistantRoute.useSearch()
    return (
      <RequireAuth adminOnly render={(user) => <AssistantPage user={user} sessionId={s} popup={popup} />} />
    )
  }, AssistantPage),
})

const librariesRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/libraries',
  component: withPage(() => <RequireAuth adminOnly render={(user) => <LibrariesPage user={user} />} />, LibrariesPage),
})

const libraryPreviewRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/library-preview',
  component: withPage(() => <RequireAuth adminOnly render={(user) => <LibraryPreviewPage user={user} />} />, LibraryPreviewPage),
})

const storageRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/storage',
  component: withPage(() => <RequireAuth adminOnly render={(user) => <StoragePage user={user} />} />, StoragePage),
})

const filesRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/files',
  validateSearch: (search: Record<string, unknown>): { source?: FsSourceType; accountId?: string } => ({
    source: search.source === 'p115' || search.source === 'local' ? search.source : undefined,
    accountId:
      typeof search.accountId === 'string' && search.accountId.trim()
        ? search.accountId.trim()
        : undefined,
  }),
  component: withPage(() => {
    const search = filesRoute.useSearch()
    return (
      <RequireAuth
        adminOnly
        render={(user) => (
          <FilesPage user={user} initialSource={search.source} initialAccountId={search.accountId} />
        )}
      />
    )
  }, FilesPage),
})

const presetsRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/presets',
  component: withPage(() => <RequireAuth adminOnly render={(user) => <PresetsPage user={user} />} />, PresetsPage),
})

const organizeRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/organize',
  component: withPage(() => <RequireAuth adminOnly render={(user) => <OrganizePage user={user} />} />, OrganizePage),
})

const discoverRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/discover',
  component: withPage(() => <RequireAuth adminOnly requestersToo render={(user) => <DiscoverPage user={user} />} />, DiscoverPage),
})

const requestsRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/requests',
  component: withPage(() => <RequireAuth adminOnly render={(user) => <RequestsPage user={user} />} />, RequestsPage),
})

const cinemaRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/cinema',
  component: withPage(() => <RequireAuth render={(user) => <CinemaPage user={user} />} />, CinemaPage),
})

const cinemaCollectionRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/cinema/collection/$collectionId',
  component: withPage(() => {
    const { collectionId } = cinemaCollectionRoute.useParams()
    return <RequireAuth render={(user) => <CinemaCollectionPage user={user} collectionId={collectionId} />} />
  }, CinemaCollectionPage),
})

const cinemaItemDetailRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/cinema/item/$itemId',
  component: withPage(() => {
    const { itemId } = cinemaItemDetailRoute.useParams()
    return (
      <RequireAuth render={(user) => <CinemaDetailPage user={user} itemId={itemId} />} />
    )
  }, CinemaDetailPage),
})

const tasksRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/tasks',
  validateSearch: (search: Record<string, unknown>): { status?: 'failed' } => ({
    status: search.status === 'failed' ? 'failed' : undefined,
  }),
  component: withPage(() => {
    const { status } = tasksRoute.useSearch()
    return <RequireAuth adminOnly render={(user) => <TasksPage user={user} failedOnly={status === 'failed'} />} />
  }, TasksPage),
})

const automationRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/automation',
  component: withPage(() => <RequireAuth adminOnly render={(user) => <AutomationPage user={user} />} />, AutomationPage),
})

const workflowEditorRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/automation/workflows/$id',
  component: withPage(() => {
    const { id } = workflowEditorRoute.useParams()
    return <RequireAuth adminOnly render={(user) => <WorkflowEditorPage user={user} workflowId={id} />} />
  }, WorkflowEditorPage),
})

const nowPlayingRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/now-playing',
  component: withPage(() => <RequireAuth adminOnly render={(user) => <NowPlayingPage user={user} />} />, NowPlayingPage),
})

const doctorRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/doctor',
  component: withPage(() => <RequireAuth adminOnly render={(user) => <DoctorPage user={user} />} />, DoctorPage),
})

const pluginsRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/plugins',
  validateSearch: (search: Record<string, unknown>): { open?: string } => ({
    open: typeof search.open === 'string' && search.open ? search.open : undefined,
  }),
  component: withPage(() => {
    const { open } = pluginsRoute.useSearch()
    return <RequireAuth adminOnly render={(user) => <PluginsPage user={user} openPlugin={open} />} />
  }, PluginsPage),
})

const usersRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/users',
  component: withPage(() => <RequireAuth adminOnly render={(user) => <UsersPage user={user} />} />, UsersPage),
})

const settingsRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/settings',
  component: withPage(() => <RequireAuth adminOnly render={(user) => <SettingsPage user={user} />} />, SettingsPage),
})

const setupRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/setup',
  component: withPage(SetupRouteGuard, SetupWizardPage),
})

const loginRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '/login',
  component: withPage(LoginRouteGuard, LoginPage),
})

const catchAllRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: '$',
  component: withPage(() => <RequireAuth adminOnly render={(user) => <OverviewPage user={user} />} />, OverviewPage),
})

const routeTree = rootRoute.addChildren([
  indexRoute,
  nowPlayingRoute,
  assistantRoute,
  cinemaRoute,
  cinemaItemDetailRoute,
  cinemaCollectionRoute,
  librariesRoute,
  libraryPreviewRoute,
  organizeRoute,
  tasksRoute,
  storageRoute,
  filesRoute,
  presetsRoute,
  discoverRoute,
  requestsRoute,
  automationRoute,
  workflowEditorRoute,
  doctorRoute,
  pluginsRoute,
  usersRoute,
  settingsRoute,
  setupRoute,
  loginRoute,
  catchAllRoute,
])

export const router = createRouter({
  routeTree,
  // Pointing at a link loads its page code.
  defaultPreload: 'intent',
  // Search-only changes (assistant sessions, opened plugins) stay on the page and swap instantly.
  defaultViewTransition: {
    types: ({ fromLocation, pathChanged }) => (fromLocation && pathChanged ? ['page'] : false),
  },
})

declare module '@tanstack/react-router' {
  interface Register {
    router: typeof router
  }
}
