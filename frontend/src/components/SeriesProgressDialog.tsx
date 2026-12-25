import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { CheckIcon, SearchIcon } from './Icons'
import { Dialog } from './Dialog'
import {
  ApiClientError,
  fetchSeriesProgress,
  subscribeSeason,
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
  const queryKey = ['series-progress', item?.id]
  const progress = useQuery({
    queryKey,
    queryFn: () => fetchSeriesProgress(item!.id),
    enabled: item !== null,
  })
  const subscribe = useMutation({
    mutationFn: (season: number) => subscribeSeason(item!.id, season),
    onSuccess: () => void queryClient.invalidateQueries({ queryKey }),
  })

  const data = progress.data
  const error = progress.error ?? subscribe.error

  return (
    <Dialog open={item !== null} onClose={onClose} title={item?.title} subtitle={data ? statusLine(data) : ' '}>
      {progress.isPending ? (
        <div className="flex justify-center py-10">
          <span className="h-5 w-5 animate-spin rounded-full border-2 border-current border-t-transparent opacity-40" />
        </div>
      ) : null}
      {error ? (
        <p className="py-2 text-xs" style={{ color: 'var(--mrd-danger)' }}>
          {error instanceof ApiClientError ? error.message : '读取季集进度失败'}
        </p>
      ) : null}
      {data ? (
        <ul className="divide-y" style={{ borderColor: 'var(--mrd-border-subtle)' }}>
          {data.seasons.map((s) => (
            <SeasonLine
              key={s.season_number}
              season={s}
              pending={subscribe.isPending && subscribe.variables === s.season_number}
              onSubscribe={() => subscribe.mutate(s.season_number)}
              onCheck={() => onCheck(s.season_number)}
            />
          ))}
        </ul>
      ) : null}
    </Dialog>
  )
}

function SeasonLine({
  season: s,
  pending,
  onSubscribe,
  onCheck,
}: {
  season: SeasonProgressRow
  pending: boolean
  onSubscribe: () => void
  onCheck: () => void
}) {
  const scale = Math.max(s.total, s.have, 1)
  const complete = s.aired > 0 && s.missing.length === 0
  const canSubscribe = s.missing.length > 0 || s.aired < s.total

  return (
    <li className="py-3" style={{ borderColor: 'var(--mrd-border-subtle)' }}>
      <div className="flex items-center gap-3">
        <span className="w-12 shrink-0 text-xs font-medium">第 {s.season_number} 季</span>
        <div
          className="relative h-1.5 flex-1 overflow-hidden rounded-full"
          style={{ backgroundColor: 'var(--mrd-bg-subtle)' }}
        >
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
        </div>
        <span
          className="w-16 shrink-0 text-right text-xs tabular-nums"
          style={{ color: complete ? 'var(--mrd-success)' : 'var(--mrd-text-secondary)' }}
        >
          {s.aired === 0 && s.have === 0 ? `0/${s.total}` : `${s.have}/${s.aired}`}
        </span>
        <div className="flex w-20 shrink-0 justify-end sm:w-24">
          {s.subscription ? (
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
          disabled={s.have === 0}
          onClick={onCheck}
          aria-label={`检查第 ${s.season_number} 季的更新`}
          title="检查更新"
          className="-mr-1.5 shrink-0 cursor-pointer rounded-lg p-1.5 hover:bg-[var(--mrd-bg-subtle)] disabled:invisible"
          style={{ color: 'var(--mrd-text-secondary)' }}
        >
          <SearchIcon size={14} />
        </button>
      </div>
      {s.missing.length > 0 ? (
        <p className="mt-1.5 pl-[60px] text-[11px]" style={{ color: 'var(--mrd-warning)' }}>
          缺 {episodeRanges(s.missing)}
        </p>
      ) : null}
    </li>
  )
}
