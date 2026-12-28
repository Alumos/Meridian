import { useRef, useState, type ReactNode } from 'react'
import { queryOptions, useQuery } from '@tanstack/react-query'
import { useInView } from 'motion/react'
import { Button, LinkButton } from './Button'
import { Dialog } from './Dialog'
import { genreName } from './DiscoverFilters'
import { ChevronRightIcon, CompassIcon, ExternalLinkIcon, FilmIcon, StarIcon } from './Icons'
import { fetchDiscoverCharts, type BrowseSource, type DiscoverChartItem } from '../lib/api'
import { errorText, mediaKindLabel } from '../lib/format'

export interface Chart {
  id: string
  label: string
}

export interface ChartGroup {
  id: string
  label: string
  /** What the order is based on. */
  note?: string
  charts: Chart[]
}

const TRENDING: ChartGroup = {
  id: 'trending',
  label: '全球热门',
  charts: [
    { id: 'trending_all', label: '本周热门' },
    { id: 'trending_tv', label: '剧集' },
    { id: 'trending_movie', label: '电影' },
    { id: 'anime', label: '动画' },
    { id: 'top_rated_movie', label: '高分电影' },
  ],
}
const BANGUMI: ChartGroup = { id: 'bangumi', label: 'Bangumi', charts: [{ id: 'bangumi_rank', label: '排行' }] }
const FILTER: ChartGroup = { id: 'discover', label: '筛选', charts: [{ id: 'discover', label: '筛选' }] }

/** Charts by site, those of plugins first. A plugin named after a site, such as `Bangumi 新番日历`, adds to it. */
export function chartGroups(sources: BrowseSource[]): ChartGroup[] {
  const bangumi = { ...BANGUMI, charts: [...BANGUMI.charts] }
  const added = new Map<string, ChartGroup>()
  for (const source of sources) {
    for (const c of source.categories) {
      const label = c.group ?? source.name
      const id = `${source.instance_id}:${label}`
      const group = label.toLowerCase().startsWith('bangumi') ? bangumi : (added.get(id) ?? { id, label, note: c.description, charts: [] })
      if (group !== bangumi) added.set(id, group)
      group.charts.push({ id: `plugin:${source.instance_id}:${c.id}`, label: c.name })
    }
  }
  return [...added.values(), TRENDING, bangumi, FILTER]
}

export function chartQuery(params: Parameters<typeof fetchDiscoverCharts>[0], page = 1, cursor?: string) {
  return queryOptions({
    queryKey: ['discover', 'charts', params, page, cursor],
    queryFn: () => fetchDiscoverCharts({ ...params, page, cursor }),
    staleTime: 5 * 60_000,
    refetchInterval: (query) => (query.state.data?.items.some((i) => i.matching) ? 3000 : false),
  })
}

const ROW_LENGTH = 20
const ROW_TILE = 'w-28 shrink-0 snap-start sm:w-36'

/** The top of a chart as one row to swipe through. */
export function ChartRow({
  chart,
  onOpenChart,
  onOpen,
}: {
  chart: Chart
  onOpenChart: () => void
  onOpen: (item: DiscoverChartItem) => void
}) {
  const ref = useRef<HTMLElement>(null)
  const list = useRef<HTMLOListElement>(null)
  const near = useInView(ref, { once: true, margin: '300px 0px' })
  const query = useQuery({ ...chartQuery({ chart: chart.id }), enabled: near })
  const items = query.data?.items.slice(0, ROW_LENGTH)
  if (items?.length === 0) return null
  return (
    <section ref={ref}>
      <div className="flex h-7 items-center gap-1">
        <h2 className="mr-auto text-base font-semibold tracking-tight">{chart.label}</h2>
        {(['往前', '往后'] as const).map((label, i) => (
          <Button
            key={label}
            variant="ghost"
            size="icon-sm"
            aria-label={`${chart.label}${label}`}
            className="pointer-coarse:hidden"
            onClick={() => {
              const row = list.current
              row?.scrollBy({ left: (i ? 0.8 : -0.8) * row.clientWidth, behavior: 'smooth' })
            }}
          >
            <ChevronRightIcon size={15} className={i ? undefined : 'rotate-180'} />
          </Button>
        ))}
        <button
          type="button"
          onClick={onOpenChart}
          aria-label={`${chart.label}的完整榜单`}
          className="ml-2 inline-flex shrink-0 cursor-pointer items-center gap-0.5 text-xs font-medium"
          style={{ color: 'var(--mrd-text-secondary)' }}
        >
          全部
          <ChevronRightIcon size={13} />
        </button>
      </div>
      {query.isError ? (
        <ChartError error={query.error} onRetry={() => void query.refetch()} />
      ) : (
        <ol
          ref={list}
          className="-mx-4 mt-2 flex snap-x scroll-px-4 gap-3 overflow-x-auto overscroll-x-contain px-4 pb-1 pt-1.5 [scrollbar-width:none] sm:-mx-6 sm:scroll-px-6 sm:gap-4 sm:px-6"
        >
          {items
            ? items.map((item, i) => (
                <li key={itemKey(item, i)} className={ROW_TILE}>
                  <TitleTile item={item} onOpen={onOpen} />
                </li>
              ))
            : Array.from({ length: ROW_LENGTH }, (_, i) => (
                <li key={i} className={ROW_TILE}>
                  <PosterSkeleton />
                </li>
              ))}
        </ol>
      )}
    </section>
  )
}

function PosterSkeleton() {
  return (
    <div>
      <div className="aspect-[2/3] animate-pulse rounded-2xl" style={{ backgroundColor: 'var(--mrd-bg-subtle)' }} />
      <div className="mt-2 h-9" />
    </div>
  )
}

const TITLE_GRID =
  'grid grid-cols-3 gap-x-2.5 gap-y-5 sm:grid-cols-[repeat(auto-fill,minmax(9.5rem,1fr))] sm:gap-x-4 sm:gap-y-6'

export function TitleGrid({ items, onOpen }: { items?: DiscoverChartItem[]; onOpen: (item: DiscoverChartItem) => void }) {
  return (
    <div className={TITLE_GRID}>
      {items
        ? items.map((item, i) => <TitleTile key={itemKey(item, i)} item={item} onOpen={onOpen} />)
        : Array.from({ length: 20 }, (_, i) => <PosterSkeleton key={i} />)}
    </div>
  )
}

function itemKey(item: DiscoverChartItem, index: number) {
  return `${item.media_kind}-${item.tmdb_id || item.bangumi_id || item.external_url || 'x'}-${index}`
}

function statusOf(item: DiscoverChartItem) {
  if (item.in_library) return { label: '已在库', color: 'var(--mrd-success)' }
  if (item.subscribed) return { label: '追踪中', color: 'var(--mrd-accent)' }
  if (item.requested) return { label: '已求片', color: 'var(--mrd-accent)' }
  return null
}

function TitleTile({ item, onOpen }: { item: DiscoverChartItem; onOpen: (item: DiscoverChartItem) => void }) {
  const status = statusOf(item)
  return (
    <button
      type="button"
      onClick={() => onOpen(item)}
      className="group block w-full min-w-0 cursor-pointer text-left"
    >
      <Poster
        url={item.poster_url}
        className="rounded-2xl shadow-md transition-transform duration-200 group-hover:-translate-y-1"
      >
        {status ? (
          <span
            className="absolute bottom-2 left-2 rounded-full px-2 py-0.5 text-[10px] font-semibold text-white"
            style={{ backgroundColor: status.color }}
          >
            {status.label}
          </span>
        ) : null}
      </Poster>
      <span className="mt-2.5 flex items-center gap-2">
        {item.rank ? (
          <span
            className={`shrink-0 text-center font-semibold leading-none tracking-tight tabular-nums ${item.rank < 100 ? 'min-w-4 text-2xl' : 'text-base'}`}
            style={{ color: item.rank <= 3 ? 'var(--mrd-accent)' : 'var(--mrd-text-tertiary)' }}
          >
            {item.rank}
          </span>
        ) : null}
        <span className="min-w-0 flex-1">
          <span className="block truncate text-[13px] font-semibold leading-tight tracking-tight" title={item.title}>
            {item.title}
          </span>
          <span
            className="mt-1 flex items-center gap-2 text-[11px] leading-none tabular-nums"
            style={{ color: 'var(--mrd-text-secondary)' }}
          >
            {item.release_year ?? mediaKindLabel(item.media_kind)}
            <Rating item={item} />
          </span>
        </span>
      </span>
    </button>
  )
}

function Poster({ url, className, children }: { url: string | null; className: string; children?: ReactNode }) {
  return (
    <span
      className={`relative block aspect-[2/3] w-full overflow-hidden ${className}`}
      style={{ backgroundColor: 'var(--mrd-bg-subtle)' }}
    >
      {url ? (
        <img src={url} alt="" loading="lazy" decoding="async" className="h-full w-full object-cover" />
      ) : (
        <span className="flex h-full items-center justify-center opacity-40">
          <FilmIcon size={28} />
        </span>
      )}
      {children}
    </span>
  )
}

function Rating({ item }: { item: DiscoverChartItem }) {
  const rating = item.rating_bangumi || item.rating_tmdb
  if (!rating) return null
  return (
    <span className="inline-flex items-center gap-0.5 font-medium" style={{ color: 'var(--mrd-warning)' }}>
      <StarIcon size={10} />
      {rating.toFixed(1)}
    </span>
  )
}

/** What `TMDb` says about a title; `actions` is what the viewer can do with it. */
export function TitleDialog({ item, onClose, actions }: { item: DiscoverChartItem; onClose: () => void; actions: ReactNode }) {
  const source = item.external_url ?? (item.bangumi_id ? `https://bgm.tv/subject/${item.bangumi_id}` : null)
  const genres = item.genre_ids.map(genreName).filter(Boolean)
  const [open, setOpen] = useState(false)
  return (
    <Dialog
      onClose={onClose}
      width="lg"
      title={item.title}
      subtitle={item.original_title && item.original_title !== item.title ? item.original_title : undefined}
      footer={
        item.tmdb_id ? (
          actions
        ) : source ? (
          <a
            href={source}
            target="_blank"
            rel="noreferrer"
            className="inline-flex h-9 items-center gap-1.5 rounded-xl px-3.5 text-xs font-medium"
            style={{ backgroundColor: 'var(--mrd-bg-subtle)' }}
          >
            打开来源页
            <ExternalLinkIcon size={13} />
          </a>
        ) : undefined
      }
    >
      <div className="flex gap-4 sm:gap-6">
        <div className="w-28 shrink-0 sm:w-44">
          <Poster url={item.poster_url} className="rounded-2xl" />
        </div>
        <div className="min-w-0 flex-1">
          <p className="flex flex-wrap items-center gap-x-3 gap-y-1 text-sm font-medium tabular-nums">
            {item.release_year ? <span>{item.release_year}</span> : null}
            <span>{mediaKindLabel(item.media_kind)}</span>
            <Rating item={item} />
          </p>
          {genres.length > 0 ? (
            <p className="mt-2 text-xs" style={{ color: 'var(--mrd-text-secondary)' }}>
              {genres.join(' / ')}
            </p>
          ) : null}
          {item.overview ? (
            <button
              type="button"
              aria-expanded={open}
              onClick={() => setOpen(!open)}
              className={`mt-3 cursor-pointer text-left text-[13px] leading-relaxed ${open ? '' : 'line-clamp-8'}`}
            >
              {item.overview}
            </button>
          ) : null}
          {item.tmdb_id ? null : (
            <p className="mt-3 text-xs" style={{ color: 'var(--mrd-warning)' }}>
              {item.matching ? '正在 TMDb 查找详情，稍后再点开看看。' : 'TMDb 还没有收录，暂时不能订阅。'}
            </p>
          )}
        </div>
      </div>
    </Dialog>
  )
}

export function TmdbMissing({ canConfigure }: { canConfigure: boolean }) {
  return (
    <div className="p-10 text-center">
      <CompassIcon size={28} className="mx-auto opacity-60" style={{ color: 'var(--mrd-accent)' }} />
      <p className="mt-3 text-sm font-semibold">填写 TMDb 密钥后就能浏览榜单和搜片</p>
      {canConfigure ? (
        <LinkButton variant="primary" className="mt-4" to="/settings">
          去填写
        </LinkButton>
      ) : null}
    </div>
  )
}

export function ChartError({ error, onRetry }: { error: unknown; onRetry: () => void }) {
  return (
    <div className="mt-3 flex items-center gap-3 text-xs" style={{ color: 'var(--mrd-danger)' }}>
      {errorText(error, '榜单暂时读不到')}
      <Button size="sm" onClick={onRetry}>
        重试
      </Button>
    </div>
  )
}
