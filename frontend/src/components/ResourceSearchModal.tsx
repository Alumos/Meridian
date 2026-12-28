import { useState } from 'react'
import { useMutation, useQueries, useQuery } from '@tanstack/react-query'
import { AnimatePresence } from 'motion/react'
import { Button, LinkButton } from './Button'
import { Dialog } from './Dialog'
import { GlassSelect, type GlassSelectOption } from './GlassSelect'
import { ArrowLeftIcon, CheckIcon, FilmIcon } from './Icons'
import { seasonName } from './MediaRequests'
import { ShareReceiveModal } from './ShareReceiveModal'
import { errorText } from '../lib/format'
import {
  fetchResourceChannels,
  formatBytes,
  formatRelativeTime,
  previewRapidResource,
  searchResources,
  takeResource,
  type DiscoverChartItem,
  type FoundRelease,
  type MediaRequest,
  type RapidPreviewFile,
} from '../lib/api'

function isRapid(r: FoundRelease) {
  return r.extra?.delivery === 'p115_rapid'
}

function isExpandableRapidCandidate(r: FoundRelease) {
  return isRapid(r) && (r.extra?.expandable === true || (typeof r.extra?.file_count === 'number' && r.extra.file_count > 1))
}

function isShare(r: FoundRelease) {
  return !isRapid(r) && (Boolean(r.share_code) || r.extra?.pan === '115' || /(?:115|115cdn|anxia)\.com\/s\//i.test(r.link ?? ''))
}

/** Points the release still costs; `null` when the site names no price. */
function unlockCost(r: FoundRelease) {
  const points = r.extra?.unlock_points
  if (r.extra?.unlocked || points === undefined) return 0
  return points
}

type ReleaseSort = 'newest' | 'oldest' | 'name' | 'name_desc'

const NAME_SORTS: GlassSelectOption[] = [
  { value: 'name', label: '文件名 A–Z' },
  { value: 'name_desc', label: '文件名 Z–A' },
]
const SORTS: GlassSelectOption[] = [
  { value: 'newest', label: '最新发布' },
  { value: 'oldest', label: '最早发布' },
  ...NAME_SORTS,
]
/** For channels that name no dates. */
const UNDATED_SORTS: GlassSelectOption[] = [{ value: 'newest', label: '默认顺序' }, ...NAME_SORTS]

const byName = new Intl.Collator('zh-CN', { numeric: true, sensitivity: 'base' })

/** Releases whose name fits the title stay ahead of the others; undated ones come last by time. */
function sortReleases(releases: FoundRelease[], sort: ReleaseSort) {
  const down = sort === 'oldest' || sort === 'name' ? 1 : -1
  return [...releases].sort((a, b) => {
    if (a.matched !== b.matched) return a.matched ? -1 : 1
    if (sort === 'name' || sort === 'name_desc') return down * byName.compare(a.title, b.title)
    if (!a.published_at || !b.published_at) return Number(!a.published_at) - Number(!b.published_at)
    return down * (Date.parse(a.published_at) - Date.parse(b.published_at))
  })
}

interface PickerTarget {
  key: string
  unit: string
  instanceId: string
  release: FoundRelease
  folderName?: string
  files: RapidPreviewFile[]
  totalBytes: number
  totalPoints?: number
}

function sortedFiles(files: RapidPreviewFile[]) {
  return [...files].sort((a, b) => {
    if (a.episode_number != null && b.episode_number != null) return a.episode_number - b.episode_number
    if (a.episode_number != null) return -1
    if (b.episode_number != null) return 1
    return 0
  })
}

export function ResourceSearchModal({
  item,
  request,
  onClose,
}: {
  item: Pick<DiscoverChartItem, 'tmdb_id' | 'media_kind' | 'title' | 'original_title' | 'release_year' | 'poster_url'>
  /** What is taken is for this media request. */
  request?: MediaRequest
  onClose: () => void
}) {
  const season = request?.season ?? null
  const media = item.tmdb_id ? { kind: item.media_kind, tmdb_id: item.tmdb_id, request: request?.id } : undefined
  const [share, setShare] = useState<{ accountId: string; link: string } | null>(null)
  const [armed, setArmed] = useState<string | null>(null)
  const [rowState, setRowState] = useState<Record<string, { done?: string; error?: string }>>({})
  const [picker, setPicker] = useState<PickerTarget | null>(null)
  const [selected, setSelected] = useState<Set<string>>(() => new Set())
  const [pickerError, setPickerError] = useState<string | null>(null)
  const [previewingKey, setPreviewingKey] = useState<string | null>(null)

  const [channelId, setChannelId] = useState<string | null>(null)
  const [sort, setSort] = useState<ReleaseSort>('newest')

  const channelsQuery = useQuery({ queryKey: ['discover', 'channels'], queryFn: fetchResourceChannels })
  // Each channel on its own, so that a slow site does not hold up the others.
  const channels = useQueries({
    queries: (channelsQuery.data ?? []).map((c) => ({
      queryKey: ['resource-search', c.instance_id, item.media_kind, item.tmdb_id, item.title, season],
      queryFn: () =>
        searchResources({
          instance_id: c.instance_id,
          kind: item.media_kind,
          tmdb_id: item.tmdb_id || null,
          title: item.title,
          original_title: item.original_title,
          year: item.release_year,
          season,
        }),
      staleTime: 5 * 60_000,
      retry: false,
    })),
    combine: (results) =>
      results.map((r, i) => ({
        id: channelsQuery.data?.[i]?.instance_id ?? '',
        name: channelsQuery.data?.[i]?.name ?? '',
        unit: channelsQuery.data?.[i]?.unit ?? '',
        pending: r.isPending,
        releases: r.data?.[0]?.releases ?? [],
        error: r.data?.[0]?.error ?? (r.isError ? errorText(r.error, '搜索失败') : null),
      })),
  })
  // Settles on the first channel to find the title, and stays there while others come in.
  const found = channels.find((c) => c.releases.some((r) => r.matched))
  if (channelId === null && found) setChannelId(found.id)
  const channel =
    channels.find((c) => c.id === channelId) ??
    (channels.some((c) => c.pending) ? undefined : (channels.find((c) => c.releases.length > 0) ?? channels[0]))
  const dated = channel?.releases.some((r) => r.published_at) ?? true
  const releases = channel ? sortReleases(channel.releases, sort) : []

  const takeMutation = useMutation({
    mutationFn: (args: { key: string; instanceId: string; release: FoundRelease; selectedFiles?: string[] }) => {
      const { matched: _matched, ...candidate } = args.release
      return takeResource({
        instance_id: args.instanceId,
        candidate,
        media,
        selected_files: args.selectedFiles,
      })
    },
    onSuccess: (res, args) => {
      setArmed(null)
      setPickerError(null)
      if (res.kind === 'share') {
        setShare({ accountId: res.account_id, link: res.link })
        setRowState((s) => ({ ...s, [args.key]: {} }))
        setPicker(null)
      } else if (res.kind === 'rapid') {
        const label = args.selectedFiles?.length === 1 ? '已加入单集秒传队列' : `已加入秒传队列（${res.file_count} 个文件）`
        setRowState((s) => ({ ...s, [args.key]: { done: label } }))
        setPicker(null)
        setSelected(new Set())
      } else {
        setRowState((s) => ({ ...s, [args.key]: { done: `已交给${res.downloader}` } }))
        setPicker(null)
      }
    },
    onError: (err, args) => {
      const msg = errorText(err, '取用失败')
      setArmed(null)
      if (picker && picker.key === args.key) {
        setPickerError(msg)
      }
      setRowState((s) => ({ ...s, [args.key]: { error: msg } }))
    },
  })

  const previewMutation = useMutation({
    mutationFn: (args: { key: string; instanceId: string; release: FoundRelease }) => {
      const { matched: _matched, ...candidate } = args.release
      return previewRapidResource({
        instance_id: args.instanceId,
        candidate,
        media,
      })
    },
    onMutate: (args) => {
      setPreviewingKey(args.key)
      setPickerError(null)
      setRowState((s) => ({ ...s, [args.key]: {} }))
    },
    onSuccess: (res, args) => {
      setPreviewingKey(null)
      if (res.kind === 'rapid') {
        if (res.files.length <= 1) {
          const single = res.files[0] ? [res.files[0].sha1] : undefined
          takeMutation.mutate({ key: args.key, instanceId: args.instanceId, release: args.release, selectedFiles: single })
          return
        }
        setSelected(new Set())
        setPicker({
          key: args.key,
          unit: channels.find((c) => c.id === args.instanceId)?.unit ?? '',
          instanceId: args.instanceId,
          release: args.release,
          folderName: res.folder_name,
          files: sortedFiles(res.files),
          totalBytes: res.total_bytes,
          totalPoints: res.total_points,
        })
      } else if (res.kind === 'share') {
        takeMutation.mutate({ key: args.key, instanceId: args.instanceId, release: args.release })
      } else {
        takeMutation.mutate({ key: args.key, instanceId: args.instanceId, release: args.release })
      }
    },
    onError: (err, args) => {
      setPreviewingKey(null)
      setRowState((s) => ({ ...s, [args.key]: { error: errorText(err, '获取分集清单失败') } }))
    },
  })

  const busy = takeMutation.isPending || previewMutation.isPending

  function take(key: string, instanceId: string, release: FoundRelease) {
    if (isExpandableRapidCandidate(release)) {
      previewMutation.mutate({ key, instanceId, release })
      return
    }
    if (unlockCost(release) !== 0 && armed !== key) {
      setArmed(key)
      return
    }
    takeMutation.mutate({ key, instanceId, release })
  }

  function toggleSha(sha: string) {
    setPickerError(null)
    setSelected((prev) => {
      const next = new Set(prev)
      if (next.has(sha)) next.delete(sha)
      else next.add(sha)
      return next
    })
  }

  const pickedFiles = picker ? picker.files.filter((f) => selected.has(f.sha1)) : []
  const pickedBytes = pickedFiles.reduce((acc, f) => acc + f.size_bytes, 0)
  const hasPoints = picker ? picker.files.some((f) => typeof f.points === 'number') : false
  const pickedPoints = hasPoints ? pickedFiles.reduce((acc, f) => acc + (f.points ?? 0), 0) : null

  return (
    <Dialog
      onClose={onClose}
      width="lg"
      leading={
        <div className="h-14 w-10 shrink-0 overflow-hidden rounded-lg bg-black/15">
          {item.poster_url ? (
            <img src={item.poster_url} alt="" className="h-full w-full object-cover" />
          ) : (
            <div className="flex h-full items-center justify-center opacity-40">
              <FilmIcon size={16} />
            </div>
          )}
        </div>
      }
      title={picker ? '选择要秒传的分集' : item.title}
      subtitle={
        picker
          ? picker.folderName ?? picker.release.title
          : [item.release_year, season === null ? null : seasonName(season), item.original_title !== item.title ? item.original_title : null]
              .filter(Boolean)
              .join(' · ')
      }
      toolbar={
        picker ? (
          <div className="flex flex-wrap items-center justify-between gap-2">
            <Button
              variant="ghost"
              size="sm"
              disabled={takeMutation.isPending}
              onClick={() => {
                setPicker(null)
                setPickerError(null)
                setSelected(new Set())
              }}
            >
              <ArrowLeftIcon size={13} />
              <span>返回列表</span>
            </Button>
            <div className="flex items-center gap-1.5">
              <Button
                size="sm"
                variant="tonal"
                disabled={takeMutation.isPending}
                onClick={() => setSelected(new Set(picker.files.map((f) => f.sha1)))}
              >
                全选
              </Button>
              <Button
                size="sm"
                variant="tonal"
                disabled={takeMutation.isPending}
                onClick={() =>
                  setSelected((prev) => new Set(picker.files.filter((f) => !prev.has(f.sha1)).map((f) => f.sha1)))
                }
              >
                反选
              </Button>
              <Button
                size="sm"
                variant="ghost"
                disabled={takeMutation.isPending || selected.size === 0}
                onClick={() => setSelected(new Set())}
              >
                清空
              </Button>
            </div>
          </div>
        ) : channels.length > 0 ? (
          <div className="flex items-center gap-2 max-[389px]:flex-wrap">
            <div className="min-w-0 flex-1 max-[389px]:basis-full sm:max-w-64">
              <GlassSelect
                size="sm"
                ariaLabel="渠道"
                placeholder="搜索中…"
                value={channel?.id ?? ''}
                options={channels.map((c) => ({
                  value: c.id,
                  label: c.name,
                  badge: c.pending ? '…' : c.error && c.releases.length === 0 ? '失败' : String(c.releases.length),
                }))}
                onChange={setChannelId}
              />
            </div>
            <div className="ml-auto w-32 shrink-0 max-[389px]:w-full">
              <GlassSelect
                size="sm"
                ariaLabel="排序"
                value={!dated && sort === 'oldest' ? 'newest' : sort}
                options={dated ? SORTS : UNDATED_SORTS}
                onChange={(v) => setSort(v as ReleaseSort)}
              />
            </div>
          </div>
        ) : null
      }
      footer={
        picker ? (
          <div className="flex w-full flex-wrap items-center justify-between gap-3">
            <div className="min-w-0 text-xs" style={{ color: 'var(--mrd-text-secondary)' }}>
              已选 <span className="font-semibold tabular-nums">{pickedFiles.length}</span> / {picker.files.length} 集
              {pickedFiles.length > 0 && (
                <>
                  <span> · 约 {formatBytes(pickedBytes)}</span>
                  {pickedPoints !== null && (
                    <span style={{ color: 'var(--mrd-warning)' }}> · 预计消耗 {pickedPoints} {picker.unit}</span>
                  )}
                </>
              )}
              {picker.totalPoints !== undefined && pickedFiles.length === 0 && (
                <span style={{ color: 'var(--mrd-text-tertiary)' }}> · 整季共 {picker.totalPoints} {picker.unit}，可按需勾选</span>
              )}
            </div>
            <Button
              variant="primary"
              disabled={pickedFiles.length === 0 || takeMutation.isPending}
              onClick={() =>
                takeMutation.mutate({
                  key: picker.key,
                  instanceId: picker.instanceId,
                  release: picker.release,
                  selectedFiles: pickedFiles.map((f) => f.sha1),
                })
              }
            >
              {takeMutation.isPending ? '提交中…' : `秒传已选（${pickedFiles.length} 集）`}
            </Button>
          </div>
        ) : null
      }
    >
      {picker ? (
        <div className="space-y-3">
          {pickerError && (
            <p
              className="rounded-xl px-3 py-2 text-xs font-medium"
              style={{ backgroundColor: 'var(--mrd-danger-soft)', color: 'var(--mrd-danger)' }}
            >
              {pickerError}
            </p>
          )}
          <ul className="space-y-1.5">
            {picker.files.map((f) => {
              const checked = selected.has(f.sha1)
              const epBadge = f.episode_number != null ? `E${String(f.episode_number).padStart(2, '0')}` : null
              return (
                <li
                  key={f.sha1}
                  className="flex items-center gap-3 rounded-2xl border px-3 py-2.5 transition-colors"
                  style={{
                    backgroundColor: checked ? 'var(--mrd-accent-soft)' : 'var(--mrd-bg-subtle)',
                    borderColor: checked ? 'var(--mrd-accent)' : 'transparent',
                  }}
                >
                  <label className="flex min-w-0 flex-1 cursor-pointer items-center gap-3">
                    <input
                      type="checkbox"
                      checked={checked}
                      disabled={takeMutation.isPending}
                      onChange={() => toggleSha(f.sha1)}
                      className="h-4 w-4 shrink-0 cursor-pointer accent-[var(--mrd-accent)]"
                    />
                    {epBadge && (
                      <span
                        className="shrink-0 rounded-md px-1.5 py-0.5 font-mono text-[11px] font-semibold"
                        style={{ backgroundColor: 'var(--mrd-bg-popover)', color: 'var(--mrd-accent)' }}
                      >
                        {epBadge}
                      </span>
                    )}
                    <div className="min-w-0 flex-1">
                      <p className="truncate text-xs font-medium" title={f.file_name}>
                        {f.file_name}
                      </p>
                      <p className="mt-0.5 flex items-center gap-2 text-[11px] tabular-nums" style={{ color: 'var(--mrd-text-tertiary)' }}>
                        <span>{formatBytes(f.size_bytes)}</span>
                        {typeof f.points === 'number' && (
                          <span style={{ color: 'var(--mrd-warning)' }}>{f.points} {picker.unit}</span>
                        )}
                      </p>
                    </div>
                  </label>
                  <Button
                    size="sm"
                    variant="tonal"
                    disabled={takeMutation.isPending}
                    onClick={() =>
                      takeMutation.mutate({
                        key: picker.key,
                        instanceId: picker.instanceId,
                        release: picker.release,
                        selectedFiles: [f.sha1],
                      })
                    }
                  >
                    单集秒传
                  </Button>
                </li>
              )
            })}
          </ul>
        </div>
      ) : channelsQuery.isError || channelsQuery.data?.length === 0 ? (
        <div className="flex flex-col items-center gap-3 py-10 text-xs" style={{ color: 'var(--mrd-text-tertiary)' }}>
          <p>{channelsQuery.isError ? errorText(channelsQuery.error, '搜索失败') : '没有开启的搜索插件'}</p>
          <LinkButton variant="tonal" size="sm" to="/plugins">
            去插件中心
          </LinkButton>
        </div>
      ) : !channel || channel.pending ? (
        <div className="space-y-2">
          {[0, 1, 2, 3].map((i) => (
            <div key={i} className="h-14 animate-pulse rounded-2xl" style={{ backgroundColor: 'var(--mrd-bg-subtle)' }} />
          ))}
        </div>
      ) : (
        <>
          {(channel.error || releases.length === 0) && (
            <p
              className={`text-center text-xs ${releases.length === 0 ? 'py-10' : 'pb-3'}`}
              style={{ color: 'var(--mrd-text-tertiary)' }}
            >
              {channel.error ?? '没有找到资源'}
            </p>
          )}
          <ul className="space-y-1.5">
            {releases.map((r) => {
              const key = `${channel.id}:${r.id}`
              const cost = unlockCost(r)
              const state = rowState[key]
              const pending = (takeMutation.isPending && takeMutation.variables?.key === key) || previewingKey === key
              const expandable = isExpandableRapidCandidate(r)
              const fileCount = typeof r.extra?.file_count === 'number' ? r.extra.file_count : null
              const facts = [
                r.size_bytes ? formatBytes(r.size_bytes) : null,
                fileCount && fileCount > 1 ? `${fileCount} 集` : null,
                r.resolution,
                r.subtitle,
                r.seeders != null && !isShare(r) && !isRapid(r) ? `${r.seeders} 做种` : null,
                r.published_at ? formatRelativeTime(r.published_at, 30) : null,
              ].filter(Boolean)
              return (
                <li
                  key={key}
                  className="flex items-center gap-3 rounded-2xl px-3.5 py-2.5"
                  style={{ backgroundColor: 'var(--mrd-bg-subtle)', opacity: r.matched ? 1 : 0.55 }}
                >
                  <div className="min-w-0 flex-1">
                    <p className="break-all text-xs font-medium">
                      {r.title}
                    </p>
                    <p className="mt-1 flex flex-wrap items-center gap-x-2 gap-y-0.5 text-[11px]" style={{ color: 'var(--mrd-text-tertiary)' }}>
                      <span
                        className="rounded-md px-1.5 py-px font-medium"
                        style={
                          isShare(r) || isRapid(r)
                            ? { backgroundColor: 'var(--mrd-accent-soft)', color: 'var(--mrd-accent)' }
                            : { backgroundColor: 'var(--mrd-bg-popover)' }
                        }
                      >
                        {isRapid(r) ? '115 秒传' : isShare(r) ? '115' : '磁力'}
                      </span>
                      {facts.map((f) => (
                        <span key={f}>{f}</span>
                      ))}
                      {cost !== 0 && <span style={{ color: 'var(--mrd-warning)' }}>{cost === null ? `未标明${channel.unit}` : `${cost} ${channel.unit}`}</span>}
                    </p>
                    {state?.error && (
                      <p className="mt-1 text-[11px]" style={{ color: 'var(--mrd-text-secondary)' }}>
                        {state.error}
                      </p>
                    )}
                  </div>
                  {state?.done ? (
                    <span className="inline-flex shrink-0 items-center gap-1 text-[11px] font-medium" style={{ color: 'var(--mrd-success)' }}>
                      <CheckIcon size={13} />
                      {state.done}
                    </span>
                  ) : (
                    <Button
                      variant="primary"
                      size="sm"
                      disabled={busy}
                      onClick={() => take(key, channel.id, r)}
                    >
                      {pending
                        ? '加载中…'
                        : armed === key
                          ? cost === null
                            ? '确认解锁'
                            : `确认解锁 ${cost} ${channel.unit}`
                          : expandable
                            ? '选集转存'
                            : isRapid(r)
                              ? '秒传'
                              : isShare(r)
                                ? '入库'
                                : '下载'}
                    </Button>
                  )}
                </li>
              )
            })}
          </ul>
        </>
      )}

      <AnimatePresence>
        {share && (
          <ShareReceiveModal
            accountId={share.accountId}
            currentDir={{ cid: '0', label: '115 网盘根目录' }}
            initialLink={share.link}
            request={request}
            onClose={() => setShare(null)}
            onReceived={() => undefined}
          />
        )}
      </AnimatePresence>
    </Dialog>
  )
}
