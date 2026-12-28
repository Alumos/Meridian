import { useEffect, useState } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { CheckIcon, ChevronDownIcon, SearchIcon, TrashIcon } from './Icons'
import { ConfirmDialog, Dialog } from './Dialog'
import {
  ApiClientError,
  deleteLibraryPreviewEpisode,
  fetchLibraryPreviewEpisodes,
  fetchSeriesProgress,
  subscribeSeason,
  type LibraryPreviewEpisode,
  type LibraryPreviewItem,
  type SeasonProgressRow,
  type SeriesProgressDetail,
} from '../lib/api'
import { episodeRanges } from '../lib/format'

function shortDate(iso: string): string {
  const [, m, d] = iso.split('-')
  return `${Number(m)} 月 ${Number(d)} 日`
}

function statusLine(p: SeriesProgressDetail): string {
  if (!p.airing) return '已完结'
  if (p.next_air_date) {
    const ep = p.next_season && p.next_episode ? `S${p.next_season}E${p.next_episode} · ` : ''
    return `连载中 · ${ep}${shortDate(p.next_air_date)}`
  }
  return '连载中'
}

function subscriptionLabel(state: string): string {
  return state === 'fulfilled' || state === 'completed' ? '已全部入库' : '追踪补全中'
}

function episodeCode(e: LibraryPreviewEpisode): string {
  const pad = (n: number) => String(n).padStart(2, '0')
  return `S${pad(e.season_number)}E${pad(e.episode_number)}`
}

/** Season by season: what TMDB lists, what has aired and what the library holds. */
export function SeriesProgressDialog({
  item,
  onClose,
  onCheck,
}: {
  item: LibraryPreviewItem | null
  onClose: () => void
  /** Looks for new episodes and better versions of one season. */
  onCheck: (season: number) => void
}) {
  const queryClient = useQueryClient()
  const [removing, setRemoving] = useState<LibraryPreviewEpisode | null>(null)
  const queryKey = ['series-progress', item?.id]
  const episodesKey = ['library-preview', 'episodes', item?.id]
  const onTmdb = item?.media_source === 'tmdb'
  const progress = useQuery({
    queryKey,
    queryFn: () => fetchSeriesProgress(item!.id),
    enabled: item !== null && onTmdb,
  })
  const episodes = useQuery({
    queryKey: episodesKey,
    queryFn: () => fetchLibraryPreviewEpisodes(item!.id),
    enabled: item !== null,
  })
  const subscribe = useMutation({
    mutationFn: (season: number) => subscribeSeason(item!.id, season),
    onSuccess: () => void queryClient.invalidateQueries({ queryKey }),
  })
  const remove = useMutation({
    mutationFn: (episode: LibraryPreviewEpisode) => deleteLibraryPreviewEpisode(item!.id, episode.id),
    onSuccess: () => void queryClient.invalidateQueries({ queryKey: episodesKey }),
  })

  // Deleting the last episode took the series along.
  const emptied = remove.isSuccess && episodes.data?.length === 0
  useEffect(() => {
    if (!emptied) return
    remove.reset()
    onClose()
  }, [emptied, remove, onClose])

  const data = progress.data
  const error = progress.error ?? episodes.error ?? subscribe.error ?? remove.error
  const tracked = new Map(data?.seasons.map((s) => [s.season_number, s]))
  const held = episodes.data ?? []
  // Specials last.
  const seasons = [...new Set([...tracked.keys(), ...held.map((e) => e.season_number)])].sort((a, b) => (a || Infinity) - (b || Infinity))

  return (
    <Dialog open={item !== null} onClose={onClose} title={item?.title} subtitle={data ? statusLine(data) : ' '}>
      {(onTmdb && progress.isPending) || episodes.isPending ? (
        <div className="flex justify-center py-10">
          <span className="h-5 w-5 animate-spin rounded-full border-2 border-current border-t-transparent opacity-40" />
        </div>
      ) : (
        <ul className="divide-y" style={{ borderColor: 'var(--mrd-border-subtle)' }}>
          {seasons.map((n) => (
            <SeasonLine
              key={`${item?.id}-${n}`}
              number={n}
              progress={tracked.get(n)}
              episodes={held.filter((e) => e.season_number === n)}
              pending={subscribe.isPending && subscribe.variables === n}
              onSubscribe={() => subscribe.mutate(n)}
              onCheck={() => onCheck(n)}
              onDelete={setRemoving}
            />
          ))}
        </ul>
      )}
      {error ? (
        <p className="py-2 text-xs" style={{ color: 'var(--mrd-danger)' }}>
          {error instanceof ApiClientError ? error.message : '读取季集进度失败'}
        </p>
      ) : null}
      <ConfirmDialog
        open={removing !== null}
        onClose={() => setRemoving(null)}
        onConfirm={() => {
          if (removing) remove.mutate(removing)
          setRemoving(null)
        }}
        title={removing ? `彻底删除 ${episodeCode(removing)}` : ''}
        confirmLabel="彻底删除"
        danger
      >
        <p>这一集的所有版本、播放记录和本地文件都会删除，存在 115 网盘里的影片移入回收站。</p>
        {removing?.from_share ? (
          <p className="mt-2">分享里的原文件不受影响。以后再入库这个分享时会跳过这一集，在分享里直接勾选它才会重新入库。</p>
        ) : null}
      </ConfirmDialog>
    </Dialog>
  )
}

function SeasonLine({
  number,
  progress: s,
  episodes,
  pending,
  onSubscribe,
  onCheck,
  onDelete,
}: {
  number: number
  /** Unknown for specials and series not matched on TMDB. */
  progress: SeasonProgressRow | undefined
  episodes: LibraryPreviewEpisode[]
  pending: boolean
  onSubscribe: () => void
  onCheck: () => void
  onDelete: (episode: LibraryPreviewEpisode) => void
}) {
  const [open, setOpen] = useState(false)
  const scale = s ? Math.max(s.total, s.have, 1) : 1
  const complete = s !== undefined && s.aired > 0 && s.missing.length === 0
  const canSubscribe = s !== undefined && (s.missing.length > 0 || s.aired < s.total)
  const unreadable = episodes.filter((e) => e.unreadable).map((e) => e.episode_number)

  return (
    <li className="py-3" style={{ borderColor: 'var(--mrd-border-subtle)' }}>
      <div className="flex items-center gap-1.5 sm:gap-3">
        <button
          type="button"
          disabled={episodes.length === 0}
          onClick={() => setOpen(!open)}
          aria-expanded={open}
          className="flex w-[68px] shrink-0 cursor-pointer items-center gap-1 whitespace-nowrap text-left text-xs font-medium disabled:cursor-default"
        >
          <ChevronDownIcon
            size={12}
            className={`shrink-0 transition-transform duration-150 ${open ? '' : '-rotate-90'} ${episodes.length ? '' : 'invisible'}`}
            style={{ color: 'var(--mrd-text-tertiary)' }}
          />
          {number === 0 ? '特别篇' : `第 ${number} 季`}
        </button>
        <div
          className={`relative h-1.5 flex-1 overflow-hidden rounded-full ${s ? '' : 'invisible'}`}
          style={{ backgroundColor: 'var(--mrd-bg-subtle)' }}
        >
          {s ? (
            <>
              <div
                className="absolute inset-y-0 left-0 rounded-full"
                style={{ width: `${(s.aired / scale) * 100}%`, backgroundColor: 'var(--mrd-border-subtle)' }}
              />
              <div
                className="absolute inset-y-0 left-0 rounded-full"
                style={{
                  width: `${(Math.min(s.have, scale) / scale) * 100}%`,
                  backgroundColor: complete ? 'var(--mrd-success)' : 'var(--mrd-accent)',
                }}
              />
            </>
          ) : null}
        </div>
        <span
          className="w-12 shrink-0 text-right text-xs tabular-nums sm:w-16"
          style={{ color: complete ? 'var(--mrd-success)' : 'var(--mrd-text-secondary)' }}
        >
          {!s ? `${episodes.length} 集` : s.aired === 0 && s.have === 0 ? `0/${s.total}` : `${s.have}/${s.aired}`}
        </span>
        <div className="flex w-[70px] shrink-0 justify-end sm:w-24">
          {s?.subscription ? (
            <span
              className="rounded-full px-2 py-0.5 text-[10px] font-medium"
              style={{ backgroundColor: 'var(--mrd-accent-soft)', color: 'var(--mrd-accent)' }}
            >
              {subscriptionLabel(s.subscription.state)}
            </span>
          ) : complete && !canSubscribe ? (
            <CheckIcon size={14} style={{ color: 'var(--mrd-success)' }} />
          ) : canSubscribe ? (
            <button
              type="button"
              disabled={pending}
              onClick={onSubscribe}
              className="cursor-pointer rounded-lg px-2.5 py-1 text-[11px] font-semibold text-white disabled:cursor-default disabled:opacity-50"
              style={{ backgroundColor: 'var(--mrd-accent)' }}
            >
              {pending ? '订阅中…' : '订阅'}
            </button>
          ) : null}
        </div>
        <button
          type="button"
          disabled={!s?.have}
          onClick={onCheck}
          aria-label={`检查第 ${number} 季的更新`}
          title="检查更新"
          className="-mr-1.5 shrink-0 cursor-pointer rounded-lg p-1.5 hover:bg-[var(--mrd-bg-subtle)] disabled:invisible"
          style={{ color: 'var(--mrd-text-secondary)' }}
        >
          <SearchIcon size={14} />
        </button>
      </div>
      {s?.missing.length ? (
        <p className="mt-1.5 pl-4 text-[11px]" style={{ color: 'var(--mrd-warning)' }}>
          缺 {episodeRanges(s.missing)}
        </p>
      ) : null}
      {unreadable.length > 0 && !open ? (
        <p className="mt-1.5 pl-4 text-[11px]" style={{ color: 'var(--mrd-danger)' }}>
          可能损坏 {episodeRanges(unreadable)}
        </p>
      ) : null}
      {open ? (
        <ul className="mt-2 pl-4">
          {episodes.map((e) => (
            <li key={e.id} className="flex min-h-7.5 items-center gap-2 text-xs">
              <span className="w-8 shrink-0 tabular-nums" style={{ color: 'var(--mrd-text-tertiary)' }}>
                {e.episode_number}
              </span>
              <span className="min-w-0 flex-1 truncate">{e.title}</span>
              {e.unreadable ? (
                <span className="shrink-0 text-[11px]" style={{ color: 'var(--mrd-danger)' }}>
                  可能损坏
                </span>
              ) : null}
              {e.deleting ? (
                <span className="m-2 h-3.5 w-3.5 shrink-0 animate-spin rounded-full border-2 border-current border-t-transparent opacity-40" />
              ) : (
                <button
                  type="button"
                  onClick={() => onDelete(e)}
                  aria-label={`删除 ${episodeCode(e)}`}
                  title="彻底删除"
                  className="-mr-1.5 shrink-0 cursor-pointer rounded-lg p-1.5 text-[var(--mrd-text-tertiary)] hover:bg-[var(--mrd-danger-soft)] hover:text-[var(--mrd-danger)]"
                >
                  <TrashIcon size={14} />
                </button>
              )}
            </li>
          ))}
        </ul>
      ) : null}
    </li>
  )
}
