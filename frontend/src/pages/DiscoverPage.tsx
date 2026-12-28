import { useEffect, useState } from 'react'
import { keepPreviousData, useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { AnimatePresence, motion } from 'motion/react'
import { Button, LinkButton } from '../components/Button'
import { Segmented } from '../components/Segmented'
import { notify } from '../components/Toaster'
import { AppShell } from '../components/AppShell'
import { CinemaNavBar } from '../components/CinemaNavBar'
import { EditRequestDialog, RequestCard, RequestDialog, seasonName } from '../components/MediaRequests'
import { ChartError, ChartRow, TitleDialog, TitleGrid, TmdbMissing, chartGroups, chartQuery } from '../components/DiscoverCharts'
import { Pager } from '../components/Pager'
import { SubscriptionCalendar } from '../components/SubscriptionCalendar'
import { GlassSelect } from '../components/GlassSelect'
import { ResourceSearchModal } from '../components/ResourceSearchModal'
import { ResourceChannelsButton } from '../components/ResourceChannels'
import {
  ANY,
  DEFAULT_DISCOVER_FILTER,
  DiscoverFilterBar,
  YEAR_OPTIONS,
  discoverFilterParams,
  type DiscoverFilterState,
} from '../components/DiscoverFilters'
import {
  FilmIcon,
  RefreshIcon,
  SearchIcon,
  TrashIcon,
  XIcon,
} from '../components/Icons'
import {
  acquireSubscription,
  createSubscription,
  deleteMediaRequest,
  deleteSubscription,
  fetchAcquisitions,
  fetchBrowseSources,
  fetchMediaRequests,
  fetchSubscriptions,
  formatRelativeTime,
  refreshSubscription,
  subscribeServerEvents,
  type AcquisitionRecord,
  type DiscoverChartItem,
  type MediaRequest,
  type SessionUserInfo,
  type SubscriptionView,
} from '../lib/api'
import { errorText, mediaKindLabel } from '../lib/format'

const LIST_PAGE_SIZE = 20

/** Steps back when deletions leave the current page past the last one. */
function useLastPageClamp(page: number, total: number, loaded: boolean, setPage: (page: number) => void) {
  const last = Math.max(1, Math.ceil(total / LIST_PAGE_SIZE))
  useEffect(() => {
    if (loaded && page > last) setPage(last)
  }, [loaded, page, last, setPage])
}

type DiscoverTab = 'charts' | 'subscriptions' | 'calendar' | 'mine'

export function DiscoverPage({ user }: { user: SessionUserInfo }) {
  const queryClient = useQueryClient()
  const [activeTab, setActiveTab] = useState<DiscoverTab>('charts')
  // Until one is picked, the first: a streaming platform when the plugin is installed.
  const [groupId, setGroupId] = useState<string | null>(null)
  // None shows the top of every chart of the source.
  const [chartId, setChartId] = useState<string | null>(null)
  const [filter, setFilter] = useState<DiscoverFilterState>(DEFAULT_DISCOVER_FILTER)
  const [bangumiYear, setBangumiYear] = useState(ANY)
  const [page, setPage] = useState(1)
  const [cursors, setCursors] = useState<(string | undefined)[]>([])
  const [searchInput, setSearchInput] = useState('')
  const [submittedSearch, setSubmittedSearch] = useState('')
  const [opened, setOpened] = useState<DiscoverChartItem | null>(null)
  const [resourceItem, setResourceItem] = useState<DiscoverChartItem | null>(null)
  const [asking, setAsking] = useState<DiscoverChartItem | null>(null)
  const isAdmin = user.role === 'super_admin'

  const firstPage = () => {
    setPage(1)
    setCursors([])
  }
  const search = (q: string) => {
    firstPage()
    setSearchInput(q)
    setSubmittedSearch(q.trim())
  }
  const openGroup = (id: string) => {
    firstPage()
    setGroupId(id)
    setChartId(null)
  }
  const openChart = (id: string | null) => {
    firstPage()
    setChartId(id)
  }

  const browseSources = useQuery({ queryKey: ['discover', 'browse-sources'], queryFn: fetchBrowseSources })
  const groups = chartGroups(browseSources.data?.sources ?? [])
  const group = groups.find((g) => g.id === groupId) ?? groups[0]
  const chart = group.charts.length === 1 ? group.charts[0] : group.charts.find((c) => c.id === chartId)
  const overview = !submittedSearch && !chart
  const loadingSources = browseSources.isPending && !submittedSearch
  // The first row says whether there is a TMDb key.
  const shown = chart ?? group.charts[0]
  const pluginChart = !submittedSearch && shown.id.startsWith('plugin:')
  const cursor = pluginChart ? cursors[page - 1] : undefined
  const chartParams = submittedSearch
    ? { q: submittedSearch }
    : shown.id === 'discover'
      ? { chart: shown.id, ...discoverFilterParams(filter) }
      : shown.id === 'bangumi_rank' && bangumiYear !== ANY
        ? { chart: shown.id, year: bangumiYear }
        : { chart: shown.id }
  const chartsQuery = useQuery({
    ...chartQuery(chartParams, page, cursor),
    enabled: !loadingSources,
  })
  const items = chartsQuery.data?.items
  const tmdbMissing = chartsQuery.data?.tmdb_configured === false && items?.length === 0
  const hasNext = pluginChart ? Boolean(chartsQuery.data?.next_cursor) : page < 20 && Boolean(items?.length)

  const [subsPage, setSubsPage] = useState(1)
  const subsQuery = useQuery({
    queryKey: ['discover', 'subscriptions', subsPage],
    queryFn: () => fetchSubscriptions(subsPage, LIST_PAGE_SIZE),
    placeholderData: keepPreviousData,
    enabled: isAdmin,
  })

  const acquisitionsQuery = useQuery({
    queryKey: ['discover', 'acquisitions'],
    queryFn: () => fetchAcquisitions(),
    enabled: activeTab === 'subscriptions',
    refetchInterval: (q) =>
      q.state.data?.some((a) => a.status === 'downloading') ? 30_000 : false,
  })

  useEffect(() => {
    const refresh = () => {
      for (const queryKey of [['discover', 'subscriptions'], ['discover', 'acquisitions'], ['requests']]) {
        void queryClient.invalidateQueries({ queryKey })
      }
    }
    return subscribeServerEvents({
      onSubscriptionUpdated: refresh,
      onAcquisitionUpdated: refresh,
      onRequestUpdated: refresh,
      onResync: refresh,
    })
  }, [queryClient])

  const subscribeMutation = useMutation({
    mutationFn: (item: DiscoverChartItem) =>
      createSubscription({
        tmdb_id: item.tmdb_id,
        media_kind: item.media_kind,
        title: item.title,
        original_title: item.original_title,
        release_year: item.release_year,
        poster_path: item.poster_path,
        overview: item.overview,
        target_season: null,
      }),
    onSuccess: (res) => {
      setOpened(null)
      notify({
        kind: 'ok',
        text: res.subscription.state === 'fulfilled'
          ? `《${res.subscription.title}》已经在媒体库里了。`
          : res.created
          ? `已订阅《${res.subscription.title}》，正在找资源，找到后自动入库。`
          : `《${res.subscription.title}》已在追踪列表中，无需重复添加。`,
      })
      void queryClient.invalidateQueries({ queryKey: ['discover'] })
    },
    onError: (err) => {
      notify({
        kind: 'err',
        text: errorText(err, '添加追踪订阅失败，请稍后重试。'),
      })
    },
  })

  const refreshSubMutation = useMutation({
    mutationFn: (id: string) => refreshSubscription(id),
    onSuccess: (rec) => {
      notify({
        kind: 'ok',
        text:
          rec.state === 'fulfilled'
            ? `《${rec.title}》已全部入库完成。`
            : `已刷新《${rec.title}》缺失状态：当前缺少 ${rec.missing_episodes.length} 集。`,
      })
      void queryClient.invalidateQueries({ queryKey: ['discover'] })
    },
    onError: (err) => {
      notify({
        kind: 'err',
        text: errorText(err, '刷新订阅进度失败，请稍后重试。'),
      })
    },
  })

  const acquireMutation = useMutation({
    mutationFn: (id: string) => acquireSubscription(id),
    onSuccess: (r) => {
      notify(
        r.skipped
          ? { kind: 'err', text: `${r.skipped}。` }
          : { kind: r.failed > 0 && r.submitted === 0 ? 'err' : 'ok', text: `${r.note ?? '已有资源在下载或整理中'}。` },
      )
      void queryClient.invalidateQueries({ queryKey: ['discover', 'subscriptions'] })
      void queryClient.invalidateQueries({ queryKey: ['discover', 'acquisitions'] })
    },
    onError: (err) => {
      notify({
        kind: 'err',
        text: errorText(err, '搜索下载失败，请稍后重试。'),
      })
    },
  })

  const deleteSubMutation = useMutation({
    mutationFn: (id: string) => deleteSubscription(id),
    onSuccess: () => {
      notify({ kind: 'ok', text: '已取消该条影视订阅。' })
      void queryClient.invalidateQueries({ queryKey: ['discover'] })
    },
  })

  const subscriptions = subsQuery.data?.items ?? []
  const subsTotal = subsQuery.data?.total ?? 0
  useLastPageClamp(subsPage, subsTotal, Boolean(subsQuery.data), setSubsPage)

  const content = (
    <>
      <motion.div
        initial={{ opacity: 0, y: 8 }}
        animate={{ opacity: 1, y: 0 }}
        transition={{ duration: 0.22 }}
        className="space-y-5"
      >
        <div className="flex flex-wrap items-center justify-between gap-3">
          <Segmented
            tabs
            tone="plain"
            label="发现与订阅"
            value={activeTab}
            onChange={setActiveTab}
            options={
              isAdmin
                ? [
                    { value: 'charts', label: '发现' },
                    { value: 'subscriptions', label: '订阅', count: subsTotal },
                    { value: 'calendar', label: '日历' },
                  ]
                : [
                    { value: 'charts', label: '发现' },
                    { value: 'mine', label: '我的求片' },
                  ]
            }
          />
          {activeTab === 'charts' && (
            <form
              role="search"
              onSubmit={(e) => {
                e.preventDefault()
                search(searchInput)
              }}
              className="relative w-full sm:w-72"
            >
              <SearchIcon
                size={14}
                className="pointer-events-none absolute left-3 top-1/2 -translate-y-1/2"
                style={{ color: 'var(--mrd-text-tertiary)' }}
              />
              <input
                type="search"
                enterKeyHint="search"
                value={searchInput}
                onChange={(e) => (e.target.value ? setSearchInput(e.target.value) : search(''))}
                placeholder="搜电影、剧集、动画"
                aria-label="搜片"
                className="mrd-input !py-1.5 !text-xs"
                style={{ paddingLeft: '2.15rem' }}
              />
            </form>
          )}
        </div>

        {activeTab === 'charts' && (
          <div className="mrd-surface space-y-6 rounded-[24px] p-4 sm:p-6">
            {submittedSearch ? (
              <div className="flex items-center gap-2">
                <h2 className="min-w-0 truncate text-xl font-bold tracking-tight">“{submittedSearch}”的搜索结果</h2>
                <Button variant="ghost" size="icon-sm" aria-label="退出搜索" onClick={() => search('')}>
                  <XIcon size={14} />
                </Button>
              </div>
            ) : loadingSources ? null : (
              <div className="space-y-4">
                <div
                  className="-mx-4 flex items-end border-b px-4 sm:-mx-6 sm:px-6"
                  style={{ borderColor: 'var(--mrd-border-subtle)' }}
                >
                  <nav
                    aria-label="榜单来源"
                    className="-mb-px flex min-w-0 flex-1 gap-5 overflow-x-auto overscroll-x-contain [scrollbar-width:none] max-lg:-mr-4 max-lg:pr-4 sm:gap-7 sm:max-lg:-mr-6 sm:max-lg:pr-6"
                  >
                    {groups.map((g) => (
                      <button
                        key={g.id}
                        type="button"
                        aria-current={g === group || undefined}
                        onClick={() => openGroup(g.id)}
                        className="shrink-0 cursor-pointer border-b-2 pb-3 text-[15px] font-semibold tracking-tight transition-colors"
                        style={{
                          color: g === group ? 'var(--mrd-text-primary)' : 'var(--mrd-text-secondary)',
                          borderColor: g === group ? 'var(--mrd-accent)' : 'transparent',
                        }}
                      >
                        {g.label}
                      </button>
                    ))}
                  </nav>
                  {group.note ? (
                    <p className="hidden shrink-0 pb-3.5 pl-6 text-xs lg:block" style={{ color: 'var(--mrd-text-tertiary)' }}>
                      {group.note}
                    </p>
                  ) : null}
                </div>
                {shown.id === 'discover' && (
                  <DiscoverFilterBar
                    value={filter}
                    onChange={(next) => {
                      firstPage()
                      setFilter(next)
                    }}
                  />
                )}
                {chart && group.charts.length > 1 && (
                  <Segmented
                    size="sm"
                    label={group.label}
                    value={chart.id}
                    onChange={(id) => openChart(id || null)}
                    options={[{ value: '', label: '总览' }, ...group.charts.map((c) => ({ value: c.id, label: c.label }))]}
                  />
                )}
                {chart?.id === 'bangumi_rank' && (
                  <div className="w-32">
                    <GlassSelect
                      size="sm"
                      ariaLabel="年份"
                      value={bangumiYear}
                      options={YEAR_OPTIONS}
                      onChange={(v) => {
                        firstPage()
                        setBangumiYear(v)
                      }}
                    />
                  </div>
                )}
              </div>
            )}

            {loadingSources ? (
              <TitleGrid onOpen={setOpened} />
            ) : tmdbMissing ? (
              <TmdbMissing canConfigure={isAdmin} />
            ) : overview ? (
              <div className="space-y-7">
                {group.charts.map((c) => (
                  <ChartRow key={c.id} chart={c} onOpenChart={() => openChart(c.id)} onOpen={setOpened} />
                ))}
              </div>
            ) : chartsQuery.isError ? (
              <ChartError error={chartsQuery.error} onRetry={() => void chartsQuery.refetch()} />
            ) : items?.length === 0 ? (
              <p className="p-10 text-center text-xs" style={{ color: 'var(--mrd-text-secondary)' }}>
                {page > 1 ? '后面没有了' : submittedSearch ? '没有找到，换个名字试试' : '没有符合的作品'}
              </p>
            ) : (
              <TitleGrid items={items} onOpen={setOpened} />
            )}
            {!overview && (page > 1 || hasNext) && (
              <div className="flex items-center justify-center gap-3 pt-2 text-xs">
                <Button disabled={page <= 1} onClick={() => setPage(page - 1)}>
                  上一页
                </Button>
                <span className="tabular-nums" style={{ color: 'var(--mrd-text-tertiary)' }}>
                  {page}
                </span>
                <Button
                  disabled={!hasNext}
                  onClick={() => {
                    const next = chartsQuery.data?.next_cursor ?? undefined
                    setCursors((old) => [...old.slice(0, page), ...Array<undefined>(Math.max(0, page - old.length)), next])
                    setPage(page + 1)
                  }}
                >
                  下一页
                </Button>
              </div>
            )}
          </div>
        )}

        {activeTab === 'subscriptions' && (
          <SubscriptionsPanel
            subscriptions={subscriptions}
            acquisitions={acquisitionsQuery.data ?? []}
            onRefresh={(id) => refreshSubMutation.mutate(id)}
            onAcquire={(id) => acquireMutation.mutate(id)}
            onDelete={(id) => deleteSubMutation.mutate(id)}
            refreshPending={refreshSubMutation.isPending}
            acquiringId={acquireMutation.isPending ? acquireMutation.variables : undefined}
          />
        )}
        {activeTab === 'subscriptions' && (
          <Pager page={subsPage} pageSize={LIST_PAGE_SIZE} total={subsTotal} onChange={setSubsPage} />
        )}

        {activeTab === 'calendar' && <SubscriptionCalendar />}

        {activeTab === 'mine' && <MyRequests />}
      </motion.div>
      <AnimatePresence>
        {opened && (
          <TitleDialog
            key="title"
            item={opened}
            onClose={() => setOpened(null)}
            actions={
              <TitleActions
                item={opened}
                isAdmin={isAdmin}
                subscribing={subscribeMutation.isPending}
                onSubscribe={() => subscribeMutation.mutate(opened)}
                onResources={() => {
                  setOpened(null)
                  setResourceItem(opened)
                }}
                onAsk={() => {
                  setOpened(null)
                  setAsking(opened)
                }}
                onFollowUp={() => {
                  setOpened(null)
                  setActiveTab(isAdmin ? 'subscriptions' : 'mine')
                }}
              />
            }
          />
        )}
        {resourceItem && <ResourceSearchModal key="resources" item={resourceItem} onClose={() => setResourceItem(null)} />}
        {asking && <RequestDialog key="ask" item={asking} onClose={() => setAsking(null)} />}
      </AnimatePresence>
    </>
  )
  if (!isAdmin) {
    return (
      <div className="relative min-h-screen pb-16">
        <div className="mrd-ambient-bg" />
        <CinemaNavBar user={user} backToCinema showFilters={false} />
        <main className="mx-auto mt-4 max-w-[1440px] px-4 sm:px-7">{content}</main>
      </div>
    )
  }
  return (
    <AppShell
      user={user}
      title="发现与订阅"
      headerActions={
        <>
          <ResourceChannelsButton />
          <Button
            onClick={() => {
              void queryClient.invalidateQueries({ queryKey: ['discover'] })
            }}
          >
            <RefreshIcon size={14} />
            <span>刷新</span>
          </Button>
        </>
      }
    >
      {content}
    </AppShell>
  )
}

/** Watch what is there, get the rest. A series can always lack a season. */
function TitleActions({
  item,
  isAdmin,
  subscribing,
  onSubscribe,
  onResources,
  onAsk,
  onFollowUp,
}: {
  item: DiscoverChartItem
  isAdmin: boolean
  subscribing: boolean
  onSubscribe: () => void
  onResources: () => void
  onAsk: () => void
  /** Shows the subscription or request there already is. */
  onFollowUp: () => void
}) {
  const isMovie = item.media_kind === 'movie'
  const watch = item.media_item_id ? (
    <LinkButton variant="primary" to="/cinema/item/$itemId" params={{ itemId: item.media_item_id }}>
      去观看
    </LinkButton>
  ) : null
  const get = watch ? 'soft' : 'primary'
  if (!isAdmin) {
    return (
      <>
        {isMovie && item.requested ? (
          <Button onClick={onFollowUp}>查看求片</Button>
        ) : isMovie && item.in_library ? null : (
          <Button variant={get} onClick={onAsk}>
            求片
          </Button>
        )}
        {watch}
      </>
    )
  }
  return (
    <>
      <Button onClick={onResources}>
        <SearchIcon size={13} />
        搜资源
      </Button>
      {item.subscribed ? (
        <Button onClick={onFollowUp}>查看订阅</Button>
      ) : isMovie && item.in_library ? null : (
        <Button variant={get} disabled={subscribing} onClick={onSubscribe}>
          {subscribing ? '订阅中…' : '订阅'}
        </Button>
      )}
      {watch}
    </>
  )
}

function acquisitionLabel(a: AcquisitionRecord) {
  if (a.season == null) return ''
  if (a.episodes.length === 0) return `第 ${a.season} 季`
  return `第 ${a.episodes.join('、')} 集`
}

function AcquisitionLine({ a }: { a: AcquisitionRecord }) {
  const meta =
    a.status === 'downloading'
      ? { text: `下载中 ${Math.round(a.progress)}%`, color: 'var(--mrd-accent)' }
      : a.status === 'done'
        ? { text: a.downloader_plugin_id === 'p115-share' ? '已转存' : '已下载', color: 'var(--mrd-success)' }
        : { text: '失败', color: 'var(--mrd-danger)' }
  return (
    <li className="flex items-center gap-2 text-[11px]" title={a.error ?? a.release_name}>
      <span className="shrink-0 font-medium" style={{ color: meta.color }}>
        {meta.text}
      </span>
      {acquisitionLabel(a) && (
        <span className="shrink-0" style={{ color: 'var(--mrd-text-secondary)' }}>
          {acquisitionLabel(a)}
        </span>
      )}
      <span className="truncate" style={{ color: 'var(--mrd-text-tertiary)' }}>
        {a.release_name}
      </span>
    </li>
  )
}

function SubscriptionsPanel({
  subscriptions,
  acquisitions,
  onRefresh,
  onAcquire,
  onDelete,
  refreshPending,
  acquiringId,
}: {
  subscriptions: SubscriptionView[]
  acquisitions: AcquisitionRecord[]
  onRefresh: (id: string) => void
  onAcquire: (id: string) => void
  onDelete: (id: string) => void
  refreshPending: boolean
  acquiringId?: string
}) {
  if (subscriptions.length === 0) {
    return (
      <p className="mrd-surface rounded-[24px] p-10 text-center text-xs" style={{ color: 'var(--mrd-text-secondary)' }}>
        还没有订阅。在「发现」里点开一部作品就能订阅，找到资源后自动入库。
      </p>
    )
  }
  return (
    <div className="grid gap-3 lg:grid-cols-2">
      {subscriptions.map((sub) => {
        const searching = sub.state === 'searching'
        const downloads = acquisitions.filter((a) => a.subscription_id === sub.id).slice(0, 3)
        return (
          <article key={sub.id} className="mrd-surface flex gap-4 rounded-[22px] p-4">
            <div
              className="aspect-[2/3] w-22 shrink-0 self-start overflow-hidden rounded-xl sm:w-24"
              style={{ backgroundColor: 'var(--mrd-bg-subtle)' }}
            >
              {sub.poster_url ? (
                <img src={sub.poster_url} alt="" loading="lazy" decoding="async" className="h-full w-full object-cover" />
              ) : (
                <div className="flex h-full items-center justify-center opacity-40">
                  <FilmIcon size={22} />
                </div>
              )}
            </div>
            <div className="flex min-w-0 flex-1 flex-col">
              <h3 className="text-[15px] font-semibold tracking-tight wrap-anywhere">{sub.title}</h3>
              <p className="mt-0.5 text-xs" style={{ color: 'var(--mrd-text-tertiary)' }}>
                {[sub.release_year, sub.target_season === null ? mediaKindLabel(sub.media_kind) : seasonName(sub.target_season)]
                  .filter(Boolean)
                  .join(' · ')}
              </p>
              <p className="mt-2 text-[13px] font-medium" style={{ color: subscriptionColor(sub.state) }}>
                {subscriptionProgress(sub)}
              </p>
              {searching && sub.last_search_note ? (
                <p className="mt-1 text-[11px]" style={{ color: 'var(--mrd-text-secondary)' }}>
                  {sub.last_search_note}
                  {sub.last_search_at ? `（${formatRelativeTime(sub.last_search_at)}）` : ''}
                </p>
              ) : null}
              {downloads.length > 0 && (
                <ul className="mt-2 space-y-1">
                  {downloads.map((a) => (
                    <AcquisitionLine key={a.id} a={a} />
                  ))}
                </ul>
              )}
              <div className="mt-auto flex items-center gap-1.5 pt-3">
                {searching && (
                  <Button size="sm" variant="tonal" disabled={acquiringId != null} onClick={() => onAcquire(sub.id)}>
                    <SearchIcon size={12} />
                    {acquiringId === sub.id ? '正在找…' : '现在找资源'}
                  </Button>
                )}
                <Button size="sm" disabled={refreshPending} onClick={() => onRefresh(sub.id)}>
                  核对片库
                </Button>
                <Button
                  size="icon-sm"
                  variant="ghost"
                  className="ml-auto"
                  aria-label={`取消订阅《${sub.title}》`}
                  title="取消订阅"
                  onClick={() => onDelete(sub.id)}
                >
                  <TrashIcon size={13} />
                </Button>
              </div>
            </div>
          </article>
        )
      })}
    </div>
  )
}

function subscriptionColor(state: string) {
  if (state === 'fulfilled' || state === 'completed') return 'var(--mrd-success)'
  return state === 'rejected' ? 'var(--mrd-danger)' : 'var(--mrd-accent)'
}

const RANGES_LISTED = 4

/** `1–12、15、18–20` */
function episodeRanges(episodes: number[]) {
  const ranges: [number, number][] = []
  for (const n of [...episodes].sort((a, b) => a - b)) {
    const last = ranges.at(-1)
    if (last && n === last[1] + 1) last[1] = n
    else ranges.push([n, n])
  }
  const listed = ranges.slice(0, RANGES_LISTED).map(([from, to]) => (from === to ? from : `${from}–${to}`))
  return listed.join('、') + (ranges.length > RANGES_LISTED ? '…' : '')
}

/** One line on where a subscription stands. */
function subscriptionProgress(sub: SubscriptionView) {
  if (sub.state === 'fulfilled' || sub.state === 'completed') return '已全部入库'
  if (sub.state === 'rejected') return '已拒绝'
  const missing = sub.missing_episodes
  if (missing.length === 0) return sub.media_kind === 'movie' ? '正在找资源' : '等待新的一集'
  return `还缺 ${missing.length} 集：${episodeRanges(missing)}`
}

function MyRequests() {
  const queryClient = useQueryClient()
  const [page, setPage] = useState(1)
  const [editing, setEditing] = useState<MediaRequest | null>(null)
  const query = useQuery({
    queryKey: ['requests', 'mine', page],
    queryFn: () => fetchMediaRequests({ page, pageSize: LIST_PAGE_SIZE }),
    placeholderData: keepPreviousData,
  })
  const { items = [], total = 0 } = query.data ?? {}
  useLastPageClamp(page, total, Boolean(query.data), setPage)
  const remove = useMutation({
    mutationFn: (r: MediaRequest) => deleteMediaRequest(r.id),
    onError: (err) => notify({ kind: 'err', text: errorText(err, '操作失败') }),
    onSettled: () => {
      void queryClient.invalidateQueries({ queryKey: ['requests'] })
      void queryClient.invalidateQueries({ queryKey: ['discover', 'charts'] })
    },
  })
  if (query.isError || (query.data && items.length === 0)) {
    return (
      <p className="mrd-surface rounded-[24px] p-10 text-center text-xs" style={{ color: 'var(--mrd-text-secondary)' }}>
        {query.isError ? errorText(query.error, '读取求片失败') : '还没有求过片'}
      </p>
    )
  }
  return (
    <>
      <div className="grid gap-3 lg:grid-cols-2">
        {items.map((r) => (
          <RequestCard
            key={r.id}
            request={r}
            actions={
              r.status === 'approved' ? null : (
                <>
                  {r.status === 'pending' ? (
                    <Button size="sm" onClick={() => setEditing(r)}>
                      修改
                    </Button>
                  ) : null}
                  {r.status === 'fulfilled' && r.media_item_id ? (
                    <LinkButton size="sm" variant="tonal" to="/cinema/item/$itemId" params={{ itemId: r.media_item_id }}>
                      去观看
                    </LinkButton>
                  ) : null}
                  <Button size="sm" variant="danger-soft" disabled={remove.isPending} onClick={() => remove.mutate(r)}>
                    {r.status === 'pending' ? '撤回' : '删除'}
                  </Button>
                </>
              )
            }
          />
        ))}
      </div>
      <Pager page={page} pageSize={LIST_PAGE_SIZE} total={total} onChange={setPage} />
      <AnimatePresence>{editing && <EditRequestDialog request={editing} onClose={() => setEditing(null)} />}</AnimatePresence>
    </>
  )
}
