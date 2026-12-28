import { useEffect, useState } from 'react'
import { keepPreviousData, useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import { AnimatePresence, motion } from 'motion/react'
import { Button, LinkButton } from '../components/Button'
import { Segmented } from '../components/Segmented'
import { notify } from '../components/Toaster'
import { AppShell } from '../components/AppShell'
import { CinemaNavBar } from '../components/CinemaNavBar'
import { EditRequestDialog, RequestCard, RequestDialog } from '../components/MediaRequests'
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
  CompassIcon,
  FilmIcon,
  RefreshIcon,
  SearchIcon,
  SettingsIcon,
  StarIcon,
  TrashIcon,
  XIcon,
} from '../components/Icons'
import {
  acquireSubscription,
  createSubscription,
  deleteMediaRequest,
  deleteSubscription,
  fetchAcquisitions,
  fetchDiscoverCharts,
  fetchBrowseSources,
  fetchMediaRequests,
  fetchSubscriptions,
  formatRelativeTime,
  refreshSubscription,
  subscribeServerEvents,
  type AcquisitionRecord,
  type BrowseSource,
  type DiscoverChartItem,
  type MediaRequest,
  type SessionUserInfo,
  type SubscriptionRecord,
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

interface ChartGroup {
  id: string
  label: string
  charts: { id: string; label: string }[]
}

const CHART_GROUPS: ChartGroup[] = [
  {
    id: 'trending',
    label: '热门榜单',
    charts: [
      { id: 'trending_all', label: '本周综合热门' },
      { id: 'trending_movie', label: '热门电影' },
      { id: 'trending_tv', label: '热门剧集' },
      { id: 'top_rated_movie', label: '高分口碑电影' },
      { id: 'anime', label: '热门动画' },
    ],
  },
  { id: 'bangumi', label: 'Bangumi', charts: [{ id: 'bangumi_rank', label: '排行' }] },
  { id: 'discover', label: '条件筛选', charts: [{ id: 'discover', label: '条件筛选' }] },
]

/** A plugin named after a group, such as `Bangumi 新番日历`, adds to it; others get their own. */
function chartGroups(sources: BrowseSource[]): ChartGroup[] {
  const groups = CHART_GROUPS.map((g) => ({ ...g, charts: [...g.charts] }))
  for (const source of sources) {
    const charts = source.categories.map((c) => ({ id: `plugin:${source.instance_id}:${c.id}`, label: c.name }))
    const group = groups.find((g) => source.name.toLowerCase().startsWith(g.label.toLowerCase()))
    if (group) group.charts.push(...charts)
    else groups.push({ id: source.instance_id, label: source.name, charts })
  }
  return groups
}

function subscriptionStateMeta(state: string) {
  switch (state) {
    case 'fulfilled':
    case 'completed':
      return { label: '已全部入库', bg: 'var(--mrd-success-soft)', color: 'var(--mrd-success)' }
    case 'rejected':
      return { label: '已拒绝', bg: 'var(--mrd-danger-soft)', color: 'var(--mrd-danger)' }
    default:
      return { label: '追踪补全中', bg: 'var(--mrd-accent-soft)', color: 'var(--mrd-accent)' }
  }
}

const POSTER_ACTION =
  'flex h-8 min-w-0 flex-1 cursor-pointer items-center justify-center whitespace-nowrap rounded-full bg-white/95 px-1.5 text-xs font-semibold text-slate-900 transition-transform hover:scale-[1.03] disabled:cursor-default disabled:opacity-70'

export function DiscoverPage({ user }: { user: SessionUserInfo }) {
  const queryClient = useQueryClient()
  const [activeTab, setActiveTab] = useState<DiscoverTab>('charts')
  const [chart, setChart] = useState('trending_all')
  const [filter, setFilter] = useState<DiscoverFilterState>(DEFAULT_DISCOVER_FILTER)
  const [bangumiYear, setBangumiYear] = useState(ANY)
  const [page, setPage] = useState(1)
  const [cursors, setCursors] = useState<(string | undefined)[]>([])
  const [searchInput, setSearchInput] = useState('')
  const [submittedSearch, setSubmittedSearch] = useState('')
  const [resourceItem, setResourceItem] = useState<DiscoverChartItem | null>(null)
  const [asking, setAsking] = useState<DiscoverChartItem | null>(null)
  const isAdmin = user.role === 'super_admin'

  const openChart = (id: string) => {
    setSubmittedSearch('')
    setSearchInput('')
    setPage(1)
    setCursors([])
    setChart(id)
  }

  const pluginChart = !submittedSearch && chart.startsWith('plugin:')
  const browseSources = useQuery({ queryKey: ['discover', 'browse-sources'], queryFn: fetchBrowseSources })
  const groups = chartGroups(browseSources.data?.sources ?? [])
  const group = groups.find((g) => g.charts.some((c) => c.id === chart)) ?? groups[0]
  const cursor = pluginChart ? cursors[page - 1] : undefined
  const chartParams = submittedSearch
    ? { q: submittedSearch }
    : chart === 'discover'
      ? { chart, ...discoverFilterParams(filter) }
      : chart === 'bangumi_rank'
        ? { chart, year: bangumiYear === ANY ? undefined : bangumiYear }
        : { chart }
  const chartsQuery = useQuery({
    queryKey: ['discover', 'charts', chartParams, page, cursor],
    queryFn: () => fetchDiscoverCharts({ ...chartParams, page, cursor }),
  })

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
                    { value: 'charts', label: '实时片单与搜索' },
                    { value: 'subscriptions', label: `追踪订阅 · ${subsTotal}` },
                    { value: 'calendar', label: '订阅日历' },
                  ]
                : [
                    { value: 'charts', label: '片单与搜索' },
                    { value: 'mine', label: '我的求片' },
                  ]
            }
          />

          {activeTab === 'charts' && (
            <form
              onSubmit={(e) => {
                e.preventDefault()
                setPage(1)
                setCursors([])
                setSubmittedSearch(searchInput.trim())
              }}
              className="flex w-full items-center gap-2 sm:w-auto"
            >
              <div className="relative min-w-0 flex-1 sm:w-64 sm:flex-none">
                <SearchIcon
                  size={14}
                  className="pointer-events-none absolute left-3 top-1/2 -translate-y-1/2"
                  style={{ color: 'var(--mrd-text-tertiary)' }}
                />
                <input
                  type="search"
                  value={searchInput}
                  onChange={(e) => {
                    setSearchInput(e.target.value)
                    if (!e.target.value.trim()) {
                      setPage(1)
                      setSubmittedSearch('')
                    }
                  }}
                  placeholder="搜索任意电影、剧集或动画…"
                  className="mrd-input !py-1.5 !text-xs"
                  style={{ paddingLeft: '2.15rem' }}
                />
              </div>
              <Button variant="primary" type="submit">
                搜片
              </Button>
            </form>
          )}
        </div>

        {activeTab === 'charts' && (
          <div className="space-y-4">
            <div className="flex flex-wrap items-center gap-2">
              <Segmented
                label="榜单来源"
                value={submittedSearch ? '' : group.id}
                options={groups.map((g) => ({ value: g.id, label: g.label }))}
                onChange={(id) => openChart(groups.find((g) => g.id === id)?.charts[0].id ?? chart)}
              />
              {submittedSearch && (
                <span
                  className="inline-flex items-center gap-1.5 rounded-full px-3 py-1.5 text-xs font-medium"
                  style={{
                    backgroundColor: 'var(--mrd-accent-soft)',
                    color: 'var(--mrd-accent)',
                  }}
                >
                  当前搜索：{submittedSearch}
                  <button
                    type="button"
                    onClick={() => {
                      setSearchInput('')
                      setPage(1)
                      setSubmittedSearch('')
                    }}
                    className="cursor-pointer"
                  >
                    <XIcon size={12} />
                  </button>
                </span>
              )}
            </div>

            {!submittedSearch && chart === 'discover' && (
              <DiscoverFilterBar
                value={filter}
                onChange={(next) => {
                  setPage(1)
                  setFilter(next)
                }}
              />
            )}
            {!submittedSearch && group.charts.length > 1 && (
              <div className="flex flex-wrap items-center gap-1.5">
                {group.charts.map((c) => {
                  const active = chart === c.id
                  return (
                    <button
                      key={c.id}
                      type="button"
                      aria-pressed={active}
                      onClick={() => openChart(c.id)}
                      className="cursor-pointer rounded-full px-3 py-1.5 text-xs font-medium transition-colors"
                      style={{
                        backgroundColor: active ? 'var(--mrd-accent-soft)' : 'var(--mrd-bg-subtle)',
                        color: active ? 'var(--mrd-accent)' : 'var(--mrd-text-secondary)',
                      }}
                    >
                      {c.label}
                    </button>
                  )
                })}
                {chart === 'bangumi_rank' && (
                  <div className="w-32">
                    <GlassSelect
                      size="sm"
                      ariaLabel="年份"
                      value={bangumiYear}
                      options={YEAR_OPTIONS}
                      onChange={(v) => {
                        setPage(1)
                        setBangumiYear(v)
                      }}
                    />
                  </div>
                )}
              </div>
            )}

            {chartsQuery.isLoading ? (
              <div className="mrd-surface rounded-3xl p-10 text-center text-xs" style={{ color: 'var(--mrd-text-secondary)' }}>
                正在获取实时榜单并比对本地媒体库入库状态…
              </div>
            ) : chartsQuery.data && !chartsQuery.data.tmdb_configured && !pluginChart ? (
              <div className="mrd-surface rounded-[24px] p-8 text-center">
                <CompassIcon size={28} className="mx-auto opacity-60" style={{ color: 'var(--mrd-accent)' }} />
                <h2 className="mt-3 text-sm font-semibold">需要先配置 TMDb 元数据密钥</h2>
                <p className="mx-auto mt-1.5 max-w-md text-xs leading-relaxed" style={{ color: 'var(--mrd-text-secondary)' }}>
                  {chartsQuery.data.message ?? '请在系统设置中填写 TMDb 密钥并保存后，即可浏览本周热门、电影、剧集、动画榜单与搜片订阅。'}
                </p>
                <LinkButton variant="primary" className="mt-4" to="/settings">
                  <SettingsIcon size={14} />
                  <span>前往配置刮削密钥</span>
                </LinkButton>
              </div>
            ) : chartsQuery.isError ? (
              <div className="mrd-surface rounded-3xl p-8 text-center text-xs" style={{ color: 'var(--mrd-danger)' }}>
                获取实时榜单失败：{chartsQuery.error instanceof Error ? chartsQuery.error.message : '请检查网络连通性'}
              </div>
            ) : chartsQuery.data?.items.length === 0 ? (
              <p className="mrd-surface rounded-3xl p-8 text-center text-xs">这个榜单暂无条目。</p>
            ) : (
              <div className="grid grid-cols-[repeat(auto-fill,minmax(8.5rem,1fr))] gap-3 sm:grid-cols-[repeat(auto-fill,minmax(10.5rem,1fr))] sm:gap-4 2xl:grid-cols-[repeat(auto-fill,minmax(11.5rem,1fr))]">
                {(chartsQuery.data?.items ?? []).map((item, index) => (
                  <article
                    key={`${item.media_kind}-${item.tmdb_id || item.bangumi_id || item.external_url || index}`}
                    className="group flex flex-col"
                  >
                    <div
                      className="relative aspect-[2/3] w-full overflow-hidden rounded-[20px] border shadow-sm transition-[transform,box-shadow] duration-200 group-hover:-translate-y-1 group-hover:shadow-xl"
                      style={{ backgroundColor: 'var(--mrd-bg-subtle)', borderColor: 'var(--mrd-border-subtle)' }}
                    >
                      {item.poster_url ? (
                        <img
                          src={item.poster_url}
                          alt={item.title}
                          loading="lazy"
                          decoding="async"
                          className="h-full w-full object-cover transition-transform duration-300 group-hover:scale-105"
                        />
                      ) : (
                        <div className="flex h-full items-center justify-center opacity-40">
                          <FilmIcon size={28} />
                        </div>
                      )}

                      <div className="pointer-events-none absolute inset-x-2 top-2 flex items-start justify-between gap-1.5 text-[10px] font-semibold text-white">
                        <span className="flex gap-1">
                          {item.rank ? (
                            <span className="rounded-full bg-black/65 px-2 py-0.5 font-mono">{item.rank}</span>
                          ) : null}
                          {item.in_library || item.subscribed || item.requested ? (
                            <span
                              className="rounded-full px-2 py-0.5"
                              style={{ backgroundColor: item.in_library ? 'var(--mrd-success)' : 'var(--mrd-accent)' }}
                            >
                              {item.in_library ? '已在库' : item.subscribed ? '追踪中' : '已求片'}
                            </span>
                          ) : null}
                        </span>
                        {(item.rating_bangumi ?? item.rating_tmdb) ? (
                          <span className="inline-flex items-center gap-0.5 rounded-full bg-black/65 px-2 py-0.5 text-amber-300">
                            <StarIcon size={10} />
                            {(item.rating_bangumi ?? item.rating_tmdb ?? 0).toFixed(1)}
                          </span>
                        ) : null}
                      </div>

                      <div className="absolute inset-x-0 bottom-0 flex items-center gap-1.5 bg-gradient-to-t from-black/80 to-transparent p-2.5 pt-12 opacity-0 transition-opacity duration-200 group-focus-within:opacity-100 group-hover:opacity-100 pointer-coarse:opacity-100">
                        {!item.tmdb_id ? (
                          item.external_url || item.bangumi_id ? (
                            <a
                              href={item.external_url ?? `https://bgm.tv/subject/${item.bangumi_id}`}
                              target="_blank"
                              rel="noreferrer"
                              className={POSTER_ACTION}
                            >
                              {item.bangumi_id ? 'Bangumi' : '查看来源'}
                            </a>
                          ) : null
                        ) : !isAdmin ? (
                          <MemberActions item={item} onAsk={() => setAsking(item)} onOpenMine={() => setActiveTab('mine')} />
                        ) : item.in_library && item.media_item_id ? (
                          <Link
                            to="/cinema/item/$itemId"
                            params={{ itemId: item.media_item_id }}
                            className={POSTER_ACTION}
                          >
                            去观看
                          </Link>
                        ) : item.subscribed ? (
                          <button type="button" onClick={() => setActiveTab('subscriptions')} className={POSTER_ACTION}>
                            查看订阅
                          </button>
                        ) : (
                          <button
                            type="button"
                            disabled={subscribeMutation.isPending}
                            onClick={() => subscribeMutation.mutate(item)}
                            className={POSTER_ACTION}
                          >
                            订阅
                          </button>
                        )}
                        {isAdmin && (
                          <button
                            type="button"
                            onClick={() => setResourceItem(item)}
                            aria-label={`搜索《${item.title}》的资源`}
                            title="搜资源"
                            className="grid h-8 w-8 shrink-0 cursor-pointer place-items-center rounded-full bg-white/95 text-slate-900 transition-transform hover:scale-105"
                          >
                            <SearchIcon size={14} />
                          </button>
                        )}
                      </div>
                    </div>
                    <h3 className="mt-2 truncate px-0.5 text-sm font-semibold tracking-tight" title={item.title}>
                      {item.title}
                    </h3>
                    <p className="truncate px-0.5 text-[11px]" style={{ color: 'var(--mrd-text-tertiary)' }}>
                      {[item.release_year, mediaKindLabel(item.media_kind, item.media_kind)].filter(Boolean).join(' · ')}
                    </p>
                  </article>
                ))}
              </div>
            )}
            {!chartsQuery.isLoading && (pluginChart ? page > 1 || chartsQuery.data?.next_cursor : chartsQuery.data?.tmdb_configured) && (
              <div className="flex items-center justify-center gap-3 pt-2 text-xs">
                <Button disabled={page <= 1} onClick={() => setPage((p) => Math.max(1, p - 1))}>
                  上一页
                </Button>
                <span className="font-mono" style={{ color: 'var(--mrd-text-tertiary)' }}>
                  {page}
                </span>
                <Button
                  disabled={page >= 20 || (pluginChart ? !chartsQuery.data?.next_cursor : (chartsQuery.data?.items.length ?? 0) === 0)}
                  onClick={() => {
                    if (pluginChart) {
                      const next = chartsQuery.data?.next_cursor
                      if (!next) return
                      setCursors((old) => { const copy = old.slice(0, page); copy[page] = next; return copy })
                    }
                    setPage((p) => Math.min(20, p + 1))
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
        <main className="mx-auto mt-4 max-w-[1440px] px-4 sm:px-8">{content}</main>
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
              void chartsQuery.refetch()
              void subsQuery.refetch()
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

/** Watch what is there; ask for the rest. A series can always lack a season. */
function MemberActions({ item, onAsk, onOpenMine }: { item: DiscoverChartItem; onAsk: () => void; onOpenMine: () => void }) {
  const isMovie = item.media_kind === 'movie'
  return (
    <>
      {item.media_item_id ? (
        <Link to="/cinema/item/$itemId" params={{ itemId: item.media_item_id }} className={POSTER_ACTION}>
          去观看
        </Link>
      ) : null}
      {isMovie && item.requested ? (
        <button type="button" onClick={onOpenMine} className={POSTER_ACTION}>
          查看求片
        </button>
      ) : isMovie && item.in_library ? null : (
        <button type="button" onClick={onAsk} className={POSTER_ACTION}>
          求片
        </button>
      )}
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
  subscriptions: SubscriptionRecord[]
  acquisitions: AcquisitionRecord[]
  onRefresh: (id: string) => void
  onAcquire: (id: string) => void
  onDelete: (id: string) => void
  refreshPending: boolean
  acquiringId?: string
}) {
  if (subscriptions.length === 0) {
    return (
      <div className="mrd-surface rounded-[24px] p-10 text-center text-xs" style={{ color: 'var(--mrd-text-secondary)' }}>
        暂未添加任何影视追踪订阅。在「实时片单与搜索」中点击任意电影或剧集的「订阅」即可在此查看缺失集与入库进展。
      </div>
    )
  }

  return (
    <div className="grid gap-3 md:grid-cols-2">
      {subscriptions.map((sub) => {
        const meta = subscriptionStateMeta(sub.state)
        const downloads = acquisitions.filter((a) => a.subscription_id === sub.id).slice(0, 3)
        return (
          <article key={sub.id} className="mrd-surface flex flex-col justify-between gap-3 rounded-[22px] p-4">
            <div className="flex items-start justify-between gap-3">
              <div>
                <div className="flex flex-wrap items-center gap-2">
                  <h3 className="text-sm font-semibold">{sub.title}</h3>
                  <span
                    className="rounded-full px-2 py-0.5 text-[10px] font-medium"
                    style={{ backgroundColor: 'var(--mrd-bg-subtle)', color: 'var(--mrd-text-secondary)' }}
                  >
                    {mediaKindLabel(sub.media_kind, sub.media_kind)}
                    {sub.target_season != null ? ` · 第 ${sub.target_season} 季` : ''}
                  </span>
                </div>
                <p className="mt-1 text-[11px]" style={{ color: 'var(--mrd-text-tertiary)' }}>
                  {sub.release_year ? `${sub.release_year} 年 · ` : ''}
                  TMDb 编号 {sub.media_external_id}
                </p>
              </div>

              <span
                className="shrink-0 rounded-full px-2.5 py-0.5 text-[11px] font-medium"
                style={{ backgroundColor: meta.bg, color: meta.color }}
              >
                {meta.label}
              </span>
            </div>

            {sub.media_kind !== 'movie' && (
              <div
                className="rounded-xl border px-3 py-2 text-xs"
                style={{ borderColor: 'var(--mrd-border-subtle)', backgroundColor: 'var(--mrd-bg-subtle)' }}
              >
                {sub.missing_episodes.length > 0 ? (
                  <p style={{ color: 'var(--mrd-warning)' }}>
                    尚缺 {sub.missing_episodes.length} 集：第 {sub.missing_episodes.slice(0, 10).join('、')}
                    {sub.missing_episodes.length > 10 ? ' 等' : ''} 集
                  </p>
                ) : sub.state === 'fulfilled' ? (
                  <p style={{ color: 'var(--mrd-success)' }}>目标季剧集已全部入库完毕</p>
                ) : (
                  <p style={{ color: 'var(--mrd-text-secondary)' }}>点击刷新实时比对本季最新集数与库内已入库集</p>
                )}
              </div>
            )}

            {sub.state === 'searching' && sub.last_search_note && (
              <p className="text-[11px]" style={{ color: 'var(--mrd-text-secondary)' }}>
                {sub.last_search_note}
                {sub.last_search_at && (
                  <span style={{ color: 'var(--mrd-text-tertiary)' }}> · {formatRelativeTime(sub.last_search_at)}</span>
                )}
              </p>
            )}

            {downloads.length > 0 && (
              <ul className="space-y-1">
                {downloads.map((a) => (
                  <AcquisitionLine key={a.id} a={a} />
                ))}
              </ul>
            )}

            <div className="flex items-center justify-end gap-2">
              {sub.state === 'searching' && (
                <Button disabled={acquiringId != null} onClick={() => onAcquire(sub.id)}>
                  <SearchIcon size={12} />
                  <span>{acquiringId === sub.id ? '搜索中…' : '搜索下载'}</span>
                </Button>
              )}
              <Button variant="tonal" disabled={refreshPending} onClick={() => onRefresh(sub.id)}>
                <RefreshIcon size={12} />
                <span>刷新入库对比</span>
              </Button>
              <Button variant="danger-soft" onClick={() => onDelete(sub.id)}>
                <TrashIcon size={12} />
                <span>取消</span>
              </Button>
            </div>
          </article>
        )
      })}
    </div>
  )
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
