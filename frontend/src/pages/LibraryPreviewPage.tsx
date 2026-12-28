import { useEffect, useMemo, useState, type MouseEvent } from 'react'
import { Menu } from '@base-ui/react/menu'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import { AnimatePresence, motion } from 'motion/react'
import { AppShell } from '../components/AppShell'
import { Button } from '../components/Button'
import { notify, type Notice } from '../components/Toaster'
import { ConfirmDialog } from '../components/Dialog'
import { DriveIcon, useDriveIcon } from '../components/DriveIcon'
import { GlassSelect } from '../components/GlassSelect'
import {
  ArrowLeftIcon,
  CheckIcon,
  ChevronRightIcon,
  ClapperboardIcon,
  CloudIcon,
  LibraryIcon,
  RefreshIcon,
  SearchIcon,
  StarIcon,
  SubtitlesIcon,
  TrashIcon,
  TvIcon,
} from '../components/Icons'
import { Pager } from '../components/Pager'
import { SeriesProgressDialog } from '../components/SeriesProgressDialog'
import { UpgradeDialog, type UpgradeTarget } from '../components/UpgradeDialog'
import { describeLibraryDelete, describeSubtitleFill } from './TasksPage'
import { errorText } from '../lib/format'
import {
  deleteLibraryPreviewItems,
  fetchLibraryPreviewItems,
  fetchLibraryPreviewLibraries,
  fillItemSubtitles,
  formatBytes,
  libraryCoverUrl,
  mediaImageUrl,
  refreshItemMetadata,
  saveShareToDrive,
  subscribeServerEvents,
  type IngestMode,
  type LibraryPreviewItem,
  type LibraryPreviewPage as ItemsPage,
  type LibraryPreviewSummary,
  type OutboxJobRecord,
  type SessionUserInfo,
} from '../lib/api'
import { openPoster } from '../lib/posterTransition'

const PAGE_SIZE = 48
const ROW_SIZE = 16

const INGEST_STYLE: Record<IngestMode | 'expired', { label: string; color: string }> = {
  cloud: { label: '转存', color: '#10b981' },
  share: { label: '分享', color: '#38bdf8' },
  local: { label: '本地', color: '#a8a29e' },
  mixed: { label: '混合', color: '#f59e0b' },
  expired: { label: '失效', color: '#94a3b8' },
}

const INGEST_FILTERS: { value: string; label: string }[] = [
  { value: '', label: '全部' },
  { value: 'cloud', label: '转存' },
  { value: 'share', label: '分享' },
  { value: 'local', label: '本地' },
  { value: 'mixed', label: '混合' },
  { value: 'expired', label: '失效' },
]

const SORT_OPTIONS = [
  { value: 'added', label: '最近入库' },
  { value: 'title', label: '片名' },
  { value: 'year', label: '年份' },
  { value: 'rating', label: '评分' },
  { value: 'size', label: '体积' },
]

const POSTER_GRID = 'grid grid-cols-[repeat(auto-fill,minmax(128px,1fr))] gap-x-4 gap-y-5'

interface CardActions {
  converting: Set<string>
  refreshing: Set<string>
  subtitling: Set<string>
  deleting: Set<string>
  subtitleReady: boolean
  onSaveShare: (item: LibraryPreviewItem) => void
  onRefresh: (item: LibraryPreviewItem) => void
  onFillSubtitles: (item: LibraryPreviewItem) => void
  onProgress: (item: LibraryPreviewItem) => void
  /** Looks for new episodes and better versions. */
  onUpgrade: (item: LibraryPreviewItem) => void
  onDelete: (item: LibraryPreviewItem) => void
}

interface CardSelection {
  active: boolean
  selected: boolean
  onToggle: (item: LibraryPreviewItem, shiftKey: boolean) => void
  onStartSelect: (item: LibraryPreviewItem) => void
}

const ITEM_TOPICS = ['library.convert', 'library.delete', 'media.refresh_metadata', 'media.subtitle_fill']

/** A finished title job told as a toast; `null` while it is still queued or running. */
function finishedJobNotice(job: OutboxJobRecord): Notice | null {
  if (job.status === 'pending' || job.status === 'running' || job.status === 'failed_retry') return null
  const title = typeof job.payload.label === 'string' ? job.payload.label : '作品'
  const ok = (...lines: string[]): Notice => ({ kind: 'ok', text: lines.join('\n') })
  const failure = (what: string): Notice => ({ kind: 'err', text: `${title}${what}：${job.last_error}` })
  if (job.status === 'cancelled') return ok(`${title}的后台任务已停止`)
  const r = job.result_summary ?? {}
  if (job.topic === 'library.convert') {
    if (job.last_error) return failure('转存失败')
    const failed = Array.isArray(r.failed) ? (r.failed as string[]) : []
    const converted = typeof r.converted === 'number' ? r.converted : 0
    return ok(converted ? `${title}已转存 ${converted} 个文件` : `${title}没有可转存的文件`, ...failed.slice(0, 3))
  }
  if (job.topic === 'library.delete') {
    if (job.last_error) return { kind: 'err', text: `${title}失败：${job.last_error}` }
    const failed = Array.isArray(r.failed) ? (r.failed as string[]) : []
    const deleted = typeof r.deleted_items === 'number' ? r.deleted_items : 0
    if (failed.length > 0 && deleted === 0) {
      return { kind: 'err', text: [`${title}失败`, ...failed.slice(0, 3)].join('\n') }
    }
    return ok(`已完成${describeLibraryDelete(r)}`, ...failed.slice(0, 3))
  }
  if (job.topic === 'media.subtitle_fill') {
    if (job.last_error) return failure('字幕补齐失败')
    const failed = Array.isArray(r.failed) ? (r.failed as string[]) : []
    return ok(`${title}字幕补齐：${describeSubtitleFill(r)}`, ...failed.slice(0, 3))
  }
  if (job.last_error) return failure('元数据刷新失败')
  return ok(r.has_poster ? `${title}元数据已刷新` : `${title}元数据已刷新，TMDb 上仍没有海报`)
}

export function LibraryPreviewPage({ user }: { user: SessionUserInfo }) {
  const queryClient = useQueryClient()
  const [libraryId, setLibraryId] = useState('')
  const [confirm, setConfirm] = useState<LibraryPreviewItem | null>(null)
  const [deleteTargets, setDeleteTargets] = useState<LibraryPreviewItem[]>([])
  const [resetSelectionTick, setResetSelectionTick] = useState(0)
  const [progressItem, setProgressItem] = useState<LibraryPreviewItem | null>(null)
  const [upgrade, setUpgrade] = useState<UpgradeTarget | null>(null)

  const librariesQuery = useQuery({
    queryKey: ['library-preview', 'libraries'],
    queryFn: fetchLibraryPreviewLibraries,
  })
  const libraries = librariesQuery.data ?? []
  const current = libraries.find((l) => l.id === libraryId) ?? null

  useEffect(
    () =>
      subscribeServerEvents({
        onOutboxUpdated: (job) => {
          if (!ITEM_TOPICS.includes(job.topic)) return
          void queryClient.invalidateQueries({ queryKey: ['library-preview'] })
          if (job.topic === 'library.delete') void queryClient.invalidateQueries({ queryKey: ['series-progress'] })
          const notice = finishedJobNotice(job)
          if (notice) notify(notice)
        },
      }),
    [queryClient],
  )

  const queueJob = (run: (itemId: string) => Promise<OutboxJobRecord>, failure: string) => ({
    mutationFn: (item: LibraryPreviewItem) => run(item.id),
    onSuccess: () => void queryClient.invalidateQueries({ queryKey: ['library-preview', 'items'] }),
    onError: (err: Error) => notify({ kind: 'err', text: errorText(err, failure) }),
  })
  const convertMutation = useMutation(queueJob(saveShareToDrive, '转存失败'))
  const refreshMutation = useMutation(queueJob(refreshItemMetadata, '刷新元数据失败'))
  const subtitleMutation = useMutation(queueJob(fillItemSubtitles, '补齐字幕失败'))
  const deleteMutation = useMutation({
    mutationFn: (ids: string[]) => deleteLibraryPreviewItems(ids),
    onSuccess: (_job, ids) => {
      void queryClient.invalidateQueries({ queryKey: ['library-preview'] })
      setResetSelectionTick((n) => n + 1)
      notify({
        kind: 'ok',
        text: ids.length === 1 ? '已提交删除任务' : `已提交删除任务（${ids.length} 部作品）`,
      })
    },
    onError: (err: Error) => notify({ kind: 'err', text: errorText(err, '提交删除任务失败') }),
  })

  const actions = (page?: ItemsPage): CardActions => ({
    converting: new Set(page?.converting),
    refreshing: new Set(page?.refreshing),
    subtitling: new Set(page?.subtitling),
    deleting: new Set(page?.deleting),
    subtitleReady: page?.subtitle_fill_ready ?? false,
    onSaveShare: setConfirm,
    onRefresh: (item) => refreshMutation.mutate(item),
    onFillSubtitles: (item) => subtitleMutation.mutate(item),
    onProgress: setProgressItem,
    onUpgrade: (item) => setUpgrade({ item, season: null }),
    onDelete: (item) => setDeleteTargets([item]),
  })

  const dialogOpen = confirm !== null || deleteTargets.length > 0 || progressItem !== null || upgrade !== null
  const deleteFiles = deleteTargets.reduce((sum, item) => sum + item.files, 0)
  const deleteBytes = deleteTargets.reduce((sum, item) => sum + item.size_bytes, 0)
  const hasUnownedSource = deleteTargets.some((item) => item.share_files > 0 || item.ingest === 'local')

  const totals = useMemo(() => {
    const sum = (k: 'movies' | 'series' | 'episodes') => libraries.reduce((a, l) => a + l[k], 0)
    return { movies: sum('movies'), series: sum('series'), episodes: sum('episodes') }
  }, [libraries])

  const subtitle = librariesQuery.data
    ? [
        `${libraries.length} 个媒体库`,
        totals.movies ? `${totals.movies} 部电影` : null,
        totals.series ? `${totals.series} 部剧集 · ${totals.episodes} 集` : null,
      ]
        .filter(Boolean)
        .join(' · ')
    : undefined

  return (
    <AppShell user={user} title="媒体库预览" subtitle={subtitle}>
      {current ? (
        <LibraryView
          library={current}
          onBack={() => setLibraryId('')}
          actions={actions}
          onBatchDelete={setDeleteTargets}
          resetSelectionTick={resetSelectionTick}
          dialogOpen={dialogOpen}
        />
      ) : (
        <div className="space-y-8">
          <section>
            <h2 className="mb-3 text-sm font-semibold">我的媒体</h2>
            <div className="grid grid-cols-[repeat(auto-fill,minmax(180px,1fr))] gap-x-4 gap-y-4">
              {libraries.map((lib) => (
                <LibraryTile key={lib.id} lib={lib} onOpen={() => setLibraryId(lib.id)} />
              ))}
            </div>
          </section>
          {libraries
            .filter((lib) => lib.titles > 0)
            .map((lib) => (
              <LibraryRow key={lib.id} library={lib} onOpen={() => setLibraryId(lib.id)} actions={actions} />
            ))}
        </div>
      )}

      <ConfirmDialog
        open={confirm !== null}
        onClose={() => setConfirm(null)}
        onConfirm={() => {
          if (confirm) convertMutation.mutate(confirm)
          setConfirm(null)
        }}
        title="转为转存入库"
        confirmLabel="转存"
      >
        {confirm &&
          `把《${confirm.title}》的 ${confirm.share_files - confirm.expired_files} 个分享文件转存进 115 网盘的媒体库目录，之后播放不再依赖分享链接。`}
      </ConfirmDialog>

      <ConfirmDialog
        open={deleteTargets.length > 0}
        onClose={() => setDeleteTargets([])}
        onConfirm={() => {
          const ids = deleteTargets.map((item) => item.id)
          setDeleteTargets([])
          if (ids.length > 0) deleteMutation.mutate(ids)
        }}
        title={
          deleteTargets.length === 1
            ? `彻底删除《${deleteTargets[0].title}》`
            : `彻底删除所选的 ${deleteTargets.length} 部作品`
        }
        confirmLabel={deleteTargets.length === 1 ? '彻底删除' : `彻底删除 (${deleteTargets.length})`}
        pending={deleteMutation.isPending}
        danger
      >
        {deleteTargets.length > 0 && (
          <div className="space-y-3">
            <div
              className="rounded-xl border px-3 py-2.5 text-[11px]"
              style={{
                borderColor: 'var(--mrd-border-subtle)',
                backgroundColor: 'var(--mrd-bg-subtle)',
              }}
            >
              <ul className="space-y-1">
                {deleteTargets.slice(0, 6).map((item) => (
                  <li key={item.id} className="flex items-center justify-between gap-2">
                    <span className="truncate font-medium" style={{ color: 'var(--mrd-text-primary)' }}>
                      {item.title}
                    </span>
                    <span className="shrink-0 tabular-nums" style={{ color: 'var(--mrd-text-tertiary)' }}>
                      {item.media_kind === 'movie'
                        ? formatBytes(item.size_bytes)
                        : `${item.seasons ? `${item.seasons} 季 · ` : ''}${item.episodes} 集 · ${formatBytes(item.size_bytes)}`}
                    </span>
                  </li>
                ))}
              </ul>
              {deleteTargets.length > 6 ? (
                <p className="mt-1.5 border-t pt-1.5" style={{ borderColor: 'var(--mrd-border-subtle)' }}>
                  以及其余 {deleteTargets.length - 6} 部（共 {deleteFiles} 个文件 · {formatBytes(deleteBytes)}）
                </p>
              ) : deleteTargets.length > 1 ? (
                <p className="mt-1.5 border-t pt-1.5 tabular-nums" style={{ borderColor: 'var(--mrd-border-subtle)' }}>
                  合计 {deleteFiles} 个文件 · {formatBytes(deleteBytes)}
                </p>
              ) : null}
            </div>
            <ul className="list-disc space-y-1 pl-4">
              <li>115 网盘：转存入库的影片文件、伴生字幕及清空后的季与作品目录（移入回收站）。</li>
              <li>本地文件：STRM / 本地影片、NFO 元数据、外挂字幕、导出的海报与背景图及空目录。</li>
              <li>数据库与缓存：媒体库条目、季集与播放记录、图片与内封字幕缓存、整理记录及关联临时记录。</li>
            </ul>
            <p style={{ color: 'var(--mrd-text-tertiary)' }}>
              {hasUnownedSource
                ? '分享直连源与网盘插件（如夸克）的远端网盘文件不会被删除，仅清理 Meridian 本地文件与入库记录。'
                : '删除在后台执行且不可撤销；网盘插件与分享直连源的远端文件不会被删除。'}
            </p>
          </div>
        )}
      </ConfirmDialog>

      <SeriesProgressDialog
        item={progressItem}
        onClose={() => setProgressItem(null)}
        onCheck={(season) => {
          if (progressItem) setUpgrade({ item: progressItem, season })
          setProgressItem(null)
        }}
      />
      <UpgradeDialog target={upgrade} onClose={() => setUpgrade(null)} />

    </AppShell>
  )
}

function countText(lib: LibraryPreviewSummary): string {
  const parts: string[] = []
  if (lib.movies) parts.push(`${lib.movies} 部电影`)
  if (lib.series) parts.push(`${lib.series} 部剧 · ${lib.episodes} 集`)
  return parts.join(' · ') || '暂无内容'
}

function LibraryTile({ lib, onOpen }: { lib: LibraryPreviewSummary; onOpen: () => void }) {
  const cover = libraryCoverUrl(lib.id, lib.cover_sha256) ?? mediaImageUrl(lib.cover_path, 640)
  return (
    <button type="button" onClick={onOpen} className="group cursor-pointer text-left">
      <div
        className="relative aspect-video overflow-hidden rounded-2xl border transition-shadow duration-200 group-hover:shadow-lg"
        style={{ backgroundColor: 'var(--mrd-bg-subtle)', borderColor: 'var(--mrd-border-subtle)' }}
      >
        {cover ? (
          <img
            src={cover}
            alt=""
            loading="lazy"
            className="h-full w-full object-cover transition-transform duration-500 group-hover:scale-[1.03]"
          />
        ) : (
          <div className="flex h-full w-full items-center justify-center" style={{ color: 'var(--mrd-text-tertiary)' }}>
            <LibraryIcon size={26} />
          </div>
        )}
      </div>
      <p className="mt-2 truncate text-sm font-medium">{lib.name}</p>
      <p className="truncate text-[11px]" style={{ color: 'var(--mrd-text-tertiary)' }}>
        {countText(lib)}
      </p>
    </button>
  )
}

function LibraryRow({
  library,
  onOpen,
  actions,
}: {
  library: LibraryPreviewSummary
  onOpen: () => void
  actions: (page?: ItemsPage) => CardActions
}) {
  const rowQuery = useQuery({
    queryKey: ['library-preview', 'items', library.id, 'row'],
    queryFn: () =>
      fetchLibraryPreviewItems({ library_id: library.id, sort: 'added', page: 1, page_size: ROW_SIZE }),
  })
  const items = rowQuery.data?.items ?? []
  const act = actions(rowQuery.data)

  return (
    <section>
      <button
        type="button"
        onClick={onOpen}
        className="mb-3 inline-flex cursor-pointer items-center gap-1 text-sm font-semibold hover:opacity-80"
      >
        {library.name}
        <ChevronRightIcon size={15} style={{ color: 'var(--mrd-text-tertiary)' }} />
      </button>
      <div className="-mx-1 flex gap-4 overflow-x-auto px-1 pb-2">
        {items.map((item) => (
          <div key={item.id} className="w-[128px] shrink-0">
            <PreviewCard item={item} actions={act} />
          </div>
        ))}
      </div>
    </section>
  )
}

function LibraryView({
  library,
  onBack,
  actions,
  onBatchDelete,
  resetSelectionTick,
  dialogOpen,
}: {
  library: LibraryPreviewSummary
  onBack: () => void
  actions: (page?: ItemsPage) => CardActions
  onBatchDelete: (items: LibraryPreviewItem[]) => void
  resetSelectionTick: number
  dialogOpen: boolean
}) {
  const [ingest, setIngest] = useState('')
  const [search, setSearch] = useState('')
  const [query, setQuery] = useState('')
  const [sort, setSort] = useState('added')
  const [page, setPage] = useState(1)
  const [selecting, setSelecting] = useState(false)
  const [selected, setSelected] = useState<Map<string, LibraryPreviewItem>>(() => new Map())
  const [lastClickedId, setLastClickedId] = useState<string | null>(null)

  useEffect(() => {
    const t = window.setTimeout(() => setQuery(search.trim()), 300)
    return () => window.clearTimeout(t)
  }, [search])

  useEffect(() => setPage(1), [ingest, query, sort])

  useEffect(() => {
    setSelecting(false)
    setSelected(new Map())
    setLastClickedId(null)
  }, [library.id, resetSelectionTick])

  useEffect(() => {
    if (!selecting || dialogOpen) return
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        setSelecting(false)
        setSelected(new Map())
        setLastClickedId(null)
      }
    }
    window.addEventListener('keydown', onKeyDown)
    return () => window.removeEventListener('keydown', onKeyDown)
  }, [selecting, dialogOpen])

  const itemsQuery = useQuery({
    queryKey: ['library-preview', 'items', library.id, ingest, query, sort, page],
    queryFn: () =>
      fetchLibraryPreviewItems({
        library_id: library.id,
        ingest: ingest || undefined,
        q: query || undefined,
        sort,
        page,
        page_size: PAGE_SIZE,
      }),
    placeholderData: (prev) => prev,
  })
  const items = itemsQuery.data?.items ?? []
  const act = actions(itemsQuery.data)
  const selectableItems = useMemo(
    () =>
      items.filter(
        (item) =>
          !act.deleting.has(item.id) &&
          !act.converting.has(item.id) &&
          !act.refreshing.has(item.id) &&
          !act.subtitling.has(item.id),
      ),
    [items, act.deleting, act.converting, act.refreshing, act.subtitling],
  )
  const allOnPageSelected =
    selectableItems.length > 0 && selectableItems.every((item) => selected.has(item.id))
  const selectedList = useMemo(() => Array.from(selected.values()), [selected])
  const selectedBytes = useMemo(
    () => selectedList.reduce((sum, item) => sum + item.size_bytes, 0),
    [selectedList],
  )

  const exitSelection = () => {
    setSelecting(false)
    setSelected(new Map())
    setLastClickedId(null)
  }

  const toggleItem = (item: LibraryPreviewItem, shiftKey: boolean) => {
    setSelected((prev) => {
      const next = new Map(prev)
      if (shiftKey && lastClickedId) {
        const anchorIdx = items.findIndex((x) => x.id === lastClickedId)
        const targetIdx = items.findIndex((x) => x.id === item.id)
        if (anchorIdx !== -1 && targetIdx !== -1) {
          const [start, end] = anchorIdx < targetIdx ? [anchorIdx, targetIdx] : [targetIdx, anchorIdx]
          const shouldSelect = !prev.has(item.id)
          for (const candidate of items.slice(start, end + 1)) {
            if (!selectableItems.some((s) => s.id === candidate.id)) continue
            if (shouldSelect) next.set(candidate.id, candidate)
            else next.delete(candidate.id)
          }
          return next
        }
      }
      if (next.has(item.id)) next.delete(item.id)
      else next.set(item.id, item)
      return next
    })
    setLastClickedId(item.id)
  }

  const startSelect = (item: LibraryPreviewItem) => {
    setSelecting(true)
    setSelected((prev) => {
      const next = new Map(prev)
      next.set(item.id, item)
      return next
    })
    setLastClickedId(item.id)
  }

  const toggleSelectAllOnPage = () => {
    setSelected((prev) => {
      const next = new Map(prev)
      if (allOnPageSelected) {
        for (const item of selectableItems) next.delete(item.id)
      } else {
        for (const item of selectableItems) next.set(item.id, item)
      }
      return next
    })
  }

  const invertSelectionOnPage = () => {
    setSelected((prev) => {
      const next = new Map(prev)
      for (const item of selectableItems) {
        if (next.has(item.id)) next.delete(item.id)
        else next.set(item.id, item)
      }
      return next
    })
  }

  return (
    <div className={`space-y-5 ${selecting ? 'pb-24' : ''}`}>
      <div className="flex flex-wrap items-center gap-3">
        <button
          type="button"
          onClick={onBack}
          className="inline-flex cursor-pointer items-center gap-1.5 text-sm font-semibold hover:opacity-80"
        >
          <ArrowLeftIcon size={15} />
          {library.name}
        </button>
        <span className="text-xs" style={{ color: 'var(--mrd-text-tertiary)' }}>
          {countText(library)}
          {library.size_bytes > 0 ? ` · ${formatBytes(library.size_bytes)}` : ''}
        </span>
        <div className="ml-auto flex flex-wrap items-center gap-2">
          <Segmented options={INGEST_FILTERS} value={ingest} onChange={setIngest} dot />
          <label
            className="flex w-44 items-center gap-2 rounded-xl border px-3 py-1.5"
            style={{ borderColor: 'var(--mrd-border-subtle)', backgroundColor: 'var(--mrd-bg-subtle)' }}
          >
            <SearchIcon size={13} style={{ color: 'var(--mrd-text-tertiary)' }} />
            <input
              value={search}
              onChange={(e) => setSearch(e.target.value)}
              placeholder="片名或 TMDB ID"
              className="w-full bg-transparent text-xs outline-none"
            />
          </label>
          <div className="w-28">
            <GlassSelect value={sort} onChange={setSort} options={SORT_OPTIONS} size="sm" ariaLabel="排序" />
          </div>
          <button
            type="button"
            onClick={() => (selecting ? exitSelection() : setSelecting(true))}
            className="inline-flex cursor-pointer items-center gap-1.5 rounded-xl border px-3 py-1.5 text-xs font-medium transition-colors"
            style={{
              borderColor: selecting ? 'var(--mrd-accent)' : 'var(--mrd-border-subtle)',
              backgroundColor: selecting ? 'var(--mrd-accent-soft)' : 'var(--mrd-bg-subtle)',
              color: selecting ? 'var(--mrd-accent)' : 'var(--mrd-text-secondary)',
            }}
          >
            <CheckIcon size={13} />
            {selecting ? '退出选择' : '批量选择'}
          </button>
        </div>
      </div>

      {items.length === 0 && !itemsQuery.isFetching ? (
        <div
          className="mrd-surface flex flex-col items-center justify-center rounded-[24px] py-16"
          style={{ color: 'var(--mrd-text-tertiary)' }}
        >
          <ClapperboardIcon size={26} />
          <p className="mt-3 text-xs">没有符合条件的作品</p>
        </div>
      ) : (
        <div
          className={`${POSTER_GRID} transition-opacity`}
          style={{ opacity: itemsQuery.isFetching && itemsQuery.isPlaceholderData ? 0.6 : 1 }}
        >
          {items.map((item) => (
            <PreviewCard
              key={item.id}
              item={item}
              actions={act}
              selection={{
                active: selecting,
                selected: selected.has(item.id),
                onToggle: toggleItem,
                onStartSelect: startSelect,
              }}
            />
          ))}
        </div>
      )}

      <Pager page={page} pageSize={PAGE_SIZE} total={itemsQuery.data?.total ?? 0} onChange={setPage} />

      <AnimatePresence>
        {selecting ? (
          <motion.div
            initial={{ opacity: 0, y: 20, scale: 0.97 }}
            animate={{ opacity: 1, y: 0, scale: 1, transition: { type: 'spring', bounce: 0.2, duration: 0.32 } }}
            exit={{ opacity: 0, y: 16, scale: 0.98, transition: { duration: 0.16 } }}
            className="fixed bottom-5 left-1/2 z-[110] flex w-[min(calc(100vw-2rem),48rem)] -translate-x-1/2 flex-wrap items-center justify-between gap-3 rounded-2xl border px-4 py-2.5 backdrop-blur-xl"
            style={{
              backgroundColor: 'var(--mrd-bg-popover)',
              borderColor: 'var(--mrd-border-strong)',
              boxShadow: 'var(--mrd-shadow-popover)',
            }}
          >
            <div className="min-w-0 text-xs">
              {selectedList.length > 0 ? (
                <span className="font-medium tabular-nums" style={{ color: 'var(--mrd-text-primary)' }}>
                  已选 <span style={{ color: 'var(--mrd-accent)' }}>{selectedList.length}</span> 部
                  <span className="ml-1.5 font-normal" style={{ color: 'var(--mrd-text-tertiary)' }}>
                    {formatBytes(selectedBytes)}
                  </span>
                </span>
              ) : (
                <span style={{ color: 'var(--mrd-text-secondary)' }}>
                  点击海报选择，按住 Shift 可连选
                </span>
              )}
            </div>
            <div className="flex flex-wrap items-center gap-1.5">
              <Button size="sm" onClick={toggleSelectAllOnPage} disabled={selectableItems.length === 0}>
                {allOnPageSelected ? '取消本页' : '全选本页'}
              </Button>
              <Button size="sm" onClick={invertSelectionOnPage} disabled={selectableItems.length === 0}>
                反选本页
              </Button>
              {selectedList.length > 0 ? (
                <Button size="sm" onClick={() => setSelected(new Map())}>
                  清空
                </Button>
              ) : null}
              <Button size="sm" onClick={exitSelection}>
                退出
              </Button>
              <Button
                size="sm"
                variant="danger"
                disabled={selectedList.length === 0}
                onClick={() => onBatchDelete(selectedList)}
              >
                <TrashIcon size={13} />
                {selectedList.length > 0 ? `彻底删除 (${selectedList.length})` : '彻底删除'}
              </Button>
            </div>
          </motion.div>
        ) : null}
      </AnimatePresence>
    </div>
  )
}

function Segmented({
  options,
  value,
  onChange,
  dot,
}: {
  options: { value: string; label: string }[]
  value: string
  onChange: (v: string) => void
  dot?: boolean
}) {
  return (
    <div
      className="flex max-w-full overflow-x-auto rounded-xl border p-0.5"
      style={{ borderColor: 'var(--mrd-border-subtle)', backgroundColor: 'var(--mrd-bg-subtle)' }}
    >
      {options.map((o) => {
        const on = o.value === value
        const color = dot && o.value ? INGEST_STYLE[o.value as IngestMode | 'expired'].color : null
        return (
          <button
            key={o.value || 'all'}
            type="button"
            onClick={() => onChange(o.value)}
            className="flex shrink-0 cursor-pointer items-center gap-1.5 rounded-[10px] px-2.5 py-1 text-xs font-medium transition-colors"
            style={{
              backgroundColor: on ? 'var(--mrd-bg-surface)' : 'transparent',
              color: on ? 'var(--mrd-text-primary)' : 'var(--mrd-text-secondary)',
              boxShadow: on ? 'var(--mrd-shadow-card)' : undefined,
            }}
          >
            {color ? <span className="h-1.5 w-1.5 rounded-full" style={{ backgroundColor: color }} /> : null}
            {o.label}
          </button>
        )
      })}
    </div>
  )
}

function IngestChip({ mode, drives = [] }: { mode: IngestMode | 'expired'; drives?: Drive[] }) {
  const s = INGEST_STYLE[mode]
  return (
    <span className="inline-flex items-center gap-1 rounded-full bg-black/60 px-1.5 py-0.5 text-[10px] font-medium text-white backdrop-blur-md">
      {drives.map((d) => (
        <span
          key={d.icon ?? d.name}
          className="-ml-0.5 flex h-4 w-4 items-center justify-center rounded-full bg-white text-slate-600"
        >
          <DriveIcon src={d.icon} size={13} name={d.name} />
        </span>
      ))}
      <span className="h-1.5 w-1.5 rounded-full" style={{ backgroundColor: s.color }} />
      {s.label}
    </span>
  )
}

interface Drive {
  name: string
  icon: string | null
}

/** The drives a title is on; several accounts of one kind of drive share an icon. */
function drivesOf(item: LibraryPreviewItem, { accounts, iconOf }: ReturnType<typeof useDriveIcon>) {
  const drives: Drive[] = []
  for (const account of accounts.filter((a) => item.account_ids.includes(a.id))) {
    const icon = iconOf(account)
    const same = icon ? drives.find((d) => d.icon === icon) : undefined
    if (same) same.name += `、${account.display_name}`
    else drives.push({ name: account.display_name, icon })
  }
  return drives
}

const MENU_ITEM =
  'flex w-full cursor-pointer items-center gap-2 rounded-xl px-2.5 py-2 text-left outline-none data-[highlighted]:bg-[var(--mrd-bg-subtle)]'

function PreviewCard({
  item,
  actions,
  selection,
}: {
  item: LibraryPreviewItem
  actions: CardActions
  selection?: CardSelection
}) {
  const drives = drivesOf(item, useDriveIcon())
  const poster = mediaImageUrl(item.poster_path, 360)
  const spec = item.best_spec_tags ?? {}
  const busy = actions.deleting.has(item.id)
    ? '删除中'
    : actions.converting.has(item.id)
      ? '转存中'
      : actions.refreshing.has(item.id)
        ? '刷新中'
        : actions.subtitling.has(item.id)
          ? '字幕中'
          : null

  const selecting = Boolean(selection?.active)
  const selected = Boolean(selection?.selected) && !busy
  const canSelect = Boolean(selection) && !busy

  const handleSelectClick = (e: MouseEvent) => {
    e.preventDefault()
    e.stopPropagation()
    if (!selection || busy) return
    selection.onToggle(item, e.shiftKey)
  }

  const progress = item.progress
  const isSeries = item.media_kind !== 'movie'
  const sub =
    item.media_kind === 'movie'
      ? [item.release_year, formatBytes(item.size_bytes)].filter(Boolean).join(' · ')
      : [
          item.seasons ? `${item.seasons} 季` : null,
          progress ? `${progress.have}/${progress.aired} 集` : `${item.episodes} 集`,
        ]
          .filter(Boolean)
          .join(' · ')
  const subColor = progress && progress.missing > 0 ? 'var(--mrd-warning)' : 'var(--mrd-text-tertiary)'

  const posterContent = poster ? (
    <img
      src={poster}
      alt={item.title}
      loading="lazy"
      className="h-full w-full object-cover"
    />
  ) : (
    <div className="flex h-full w-full flex-col items-center justify-center p-4 text-center">
      <ClapperboardIcon size={28} style={{ color: 'var(--mrd-text-tertiary)' }} />
      <p className="mt-2 line-clamp-2 text-xs font-medium">{item.title}</p>
    </div>
  )

  return (
    <article className="group flex flex-col">
      <div
        className={`relative aspect-[2/3] w-full overflow-hidden rounded-[20px] border shadow-sm transition-[transform,box-shadow] duration-200 ${
          selecting
            ? selected
              ? 'ring-2 ring-[var(--mrd-accent)] ring-offset-2 ring-offset-[var(--mrd-bg-canvas)] shadow-lg'
              : 'hover:-translate-y-0.5 hover:shadow-md'
            : 'group-hover:-translate-y-1 group-hover:shadow-xl'
        }`}
        style={{
          backgroundColor: 'var(--mrd-bg-subtle)',
          borderColor: selected ? 'var(--mrd-accent)' : 'var(--mrd-border-subtle)',
        }}
      >
        {selecting ? (
          <button
            type="button"
            disabled={Boolean(busy)}
            onClick={handleSelectClick}
            aria-pressed={selected}
            aria-label={`${selected ? '取消选择' : '选择'} ${item.title}`}
            className="block h-full w-full cursor-pointer text-left disabled:cursor-not-allowed"
          >
            {posterContent}
            {selected ? (
              <span
                className="pointer-events-none absolute inset-0"
                style={{ backgroundColor: 'color-mix(in srgb, var(--mrd-accent) 16%, transparent)' }}
              />
            ) : null}
          </button>
        ) : (
          <Link
            to="/cinema/item/$itemId"
            params={{ itemId: item.id }}
            onClick={(e) => {
              if (poster) openPoster(e.currentTarget, { id: item.id, title: item.title, src: poster })
            }}
            className="block h-full w-full"
          >
            {posterContent}
          </Link>
        )}

        <div className="pointer-events-none absolute left-1.5 top-1.5 flex flex-col items-start gap-1">
          <IngestChip mode={item.ingest} drives={drives} />
          {item.expired_files > 0 ? <IngestChip mode="expired" /> : null}
        </div>

        {!selecting && item.rating_tmdb ? (
          <span
            className={`pointer-events-none absolute right-1.5 top-1.5 inline-flex items-center gap-0.5 rounded-full bg-black/65 px-2 py-0.5 text-[10px] font-semibold text-amber-300 backdrop-blur-md transition-opacity duration-150 ${
              canSelect ? 'sm:group-hover:opacity-0' : ''
            }`}
          >
            <StarIcon size={10} />
            {item.rating_tmdb.toFixed(1)}
          </span>
        ) : null}

        {canSelect ? (
          <button
            type="button"
            onClick={(e) => {
              e.preventDefault()
              e.stopPropagation()
              if (selecting) selection?.onToggle(item, e.shiftKey)
              else selection?.onStartSelect(item)
            }}
            aria-label={`${selected ? '取消选择' : '选择'} ${item.title}`}
            className={`absolute right-1.5 top-1.5 flex h-6 w-6 cursor-pointer items-center justify-center rounded-full border transition-all duration-150 backdrop-blur-md ${
              selecting
                ? 'opacity-100'
                : 'opacity-0 focus-visible:opacity-100 sm:group-hover:opacity-100'
            }`}
            style={{
              backgroundColor: selected ? 'var(--mrd-accent)' : 'rgba(15, 23, 42, 0.58)',
              borderColor: selected ? 'var(--mrd-accent)' : 'rgba(255, 255, 255, 0.72)',
              color: '#fff',
            }}
          >
            {selected ? <CheckIcon size={13} strokeWidth={2.5} /> : null}
          </button>
        ) : null}

        {spec.resolution || spec.dynamic_range ? (
          <div className="pointer-events-none absolute bottom-1.5 left-1.5 flex gap-1">
            {[spec.resolution, spec.dynamic_range].filter(Boolean).map((t) => (
              <span
                key={t as string}
                className="rounded-md bg-black/65 px-1.5 py-0.5 text-[10px] font-medium text-white backdrop-blur-md"
              >
                {t}
              </span>
            ))}
          </div>
        ) : null}

        {busy ? (
          <div className="absolute inset-0 flex flex-col items-center justify-center gap-2 bg-black/55 text-white backdrop-blur-[2px]">
            <span className="h-6 w-6 animate-spin rounded-full border-2 border-white/30 border-t-white" />
            <span className="text-[11px] font-medium">{busy}</span>
          </div>
        ) : selecting ? null : (
          <Menu.Root>
            <Menu.Trigger
              className="absolute bottom-1.5 right-1.5 flex h-7 w-7 cursor-pointer items-center justify-center rounded-full bg-white/95 text-sm font-bold text-slate-900 shadow-lg transition-opacity duration-200 data-[popup-open]:opacity-100 sm:opacity-0 sm:group-hover:opacity-100"
              aria-label={`${item.title} 的操作`}
            >
              ⋯
            </Menu.Trigger>
            <Menu.Portal>
              <Menu.Positioner side="top" align="end" sideOffset={6} className="z-[150]">
                <Menu.Popup className="mrd-popup min-w-36 overflow-hidden p-1.5 text-xs">
                  {item.share_files > item.expired_files ? (
                    <Menu.Item className={MENU_ITEM} onClick={() => actions.onSaveShare(item)}>
                      <CloudIcon size={13} />
                      转为转存入库
                    </Menu.Item>
                  ) : null}
                  {actions.subtitleReady ? (
                    <Menu.Item className={MENU_ITEM} onClick={() => actions.onFillSubtitles(item)}>
                      <SubtitlesIcon size={13} />
                      补齐简中字幕
                    </Menu.Item>
                  ) : null}
                  {isSeries ? (
                    <Menu.Item className={MENU_ITEM} onClick={() => actions.onProgress(item)}>
                      <TvIcon size={13} />
                      季集进度
                    </Menu.Item>
                  ) : null}
                  <Menu.Item className={MENU_ITEM} onClick={() => actions.onUpgrade(item)}>
                    <SearchIcon size={13} />
                    {item.media_kind === 'movie' ? '查找更好版本' : '查找新集与更好版本'}
                  </Menu.Item>
                  <Menu.Item className={MENU_ITEM} onClick={() => actions.onRefresh(item)}>
                    <RefreshIcon size={13} />
                    刷新元数据
                  </Menu.Item>
                  <Menu.LinkItem
                    className={MENU_ITEM}
                    closeOnClick
                    render={<Link to="/cinema/item/$itemId" params={{ itemId: item.id }} />}
                  >
                    <ClapperboardIcon size={13} />
                    在影院打开
                  </Menu.LinkItem>
                  <div className="my-1 h-px" style={{ backgroundColor: 'var(--mrd-border-subtle)' }} />
                  <Menu.Item
                    className="flex w-full cursor-pointer items-center gap-2 rounded-xl px-2.5 py-2 text-left outline-none data-[highlighted]:bg-[var(--mrd-danger-soft)]"
                    style={{ color: 'var(--mrd-danger)' }}
                    onClick={() => actions.onDelete(item)}
                  >
                    <TrashIcon size={13} />
                    彻底删除
                  </Menu.Item>
                </Menu.Popup>
              </Menu.Positioner>
            </Menu.Portal>
          </Menu.Root>
        )}
      </div>

      <div className="mt-1.5 px-0.5">
        <p className="truncate text-[13px] font-medium" title={item.original_title ?? item.title}>
          {item.title}
        </p>
        {isSeries && !selecting ? (
          <button
            type="button"
            onClick={() => actions.onProgress(item)}
            className="block max-w-full cursor-pointer truncate text-left text-[11px] hover:underline"
            style={{ color: subColor }}
          >
            {sub}
          </button>
        ) : (
          <p className="truncate text-[11px]" style={{ color: subColor }}>
            {sub}
          </p>
        )}
      </div>
    </article>
  )
}
