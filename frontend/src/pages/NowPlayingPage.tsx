import { useQuery } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import { AppShell } from '../components/AppShell'
import { TvIcon } from '../components/Icons'
import {
  fetchNowPlaying,
  formatPlaybackClock,
  mediaImageUrl,
  type NowPlayingRow,
  type SessionUserInfo,
} from '../lib/api'

const DELIVERY: Record<NowPlayingRow['delivery'], { label: string; color: string }> = {
  direct: { label: '直链 302', color: 'var(--mrd-accent)' },
  share: { label: '分享直链', color: 'var(--mrd-accent)' },
  borrow: { label: '借号秒传', color: 'var(--mrd-accent)' },
  drive: { label: '网盘直链', color: 'var(--mrd-accent)' },
  local: { label: '本地文件', color: 'var(--mrd-text-secondary)' },
  transcode: { label: '转码', color: 'var(--mrd-warning)' },
}

const STATE: Record<NowPlayingRow['state'], { label: string; color: string }> = {
  playing: { label: '播放中', color: 'var(--mrd-success)' },
  paused: { label: '已暂停', color: 'var(--mrd-warning)' },
  starting: { label: '起播中', color: 'var(--mrd-text-tertiary)' },
}

export function NowPlayingPage({ user }: { user: SessionUserInfo }) {
  const query = useQuery({
    queryKey: ['now-playing'],
    queryFn: fetchNowPlaying,
    refetchInterval: 3000,
    refetchIntervalInBackground: false,
  })
  const rows = query.data ?? []

  return (
    <AppShell user={user} title="播放状态" subtitle={rows.length ? `${rows.length} 个播放` : undefined}>
      {rows.length === 0 ? (
        <section className="mrd-surface flex flex-col items-center rounded-[28px] px-6 py-16 text-center">
          <TvIcon size={28} style={{ color: 'var(--mrd-text-tertiary)' }} />
          <p className="mt-3 text-sm" style={{ color: 'var(--mrd-text-secondary)' }}>
            {query.isPending ? '正在读取…' : query.isError ? '读取失败' : '当前没有播放'}
          </p>
        </section>
      ) : (
        <div className="space-y-3">
          {rows.map((row) => (
            <NowPlayingCard key={`${row.user_id ?? row.ip}-${row.media_file_id}-${row.started_at}`} row={row} />
          ))}
        </div>
      )}
    </AppShell>
  )
}

function NowPlayingCard({ row }: { row: NowPlayingRow }) {
  const poster = mediaImageUrl(row.poster_path, 160)
  const delivery = DELIVERY[row.delivery]
  const state = STATE[row.state]
  const progress =
    row.position_ms != null && row.duration_ms ? Math.min(100, (row.position_ms / row.duration_ms) * 100) : null
  const title = (
    <span className="truncate text-[15px] font-semibold" style={{ color: 'var(--mrd-text-primary)' }}>
      {row.title}
    </span>
  )
  const viewer = [row.client, row.device].filter(Boolean).join(' · ')

  return (
    <article className="mrd-surface flex gap-4 rounded-[22px] p-4">
      <div
        className="h-[96px] w-[64px] shrink-0 overflow-hidden rounded-xl"
        style={{ background: 'var(--mrd-bg-subtle)' }}
      >
        {poster ? <img src={poster} alt="" className="h-full w-full object-cover" loading="lazy" /> : null}
      </div>

      <div className="flex min-w-0 flex-1 flex-col justify-between gap-2">
        <div className="flex items-start justify-between gap-3">
          <div className="min-w-0">
            <div className="flex min-w-0">
              {row.media_item_id ? (
                <Link to="/cinema/item/$itemId" params={{ itemId: row.media_item_id }} className="min-w-0 truncate hover:underline">
                  {title}
                </Link>
              ) : (
                title
              )}
            </div>
            {row.episode ? (
              <p className="truncate text-xs" style={{ color: 'var(--mrd-text-secondary)' }}>
                {row.episode}
              </p>
            ) : null}
          </div>
          <span className="flex shrink-0 items-center gap-1.5 text-xs" style={{ color: state.color }}>
            <span className={`h-2 w-2 rounded-full ${row.state === 'playing' ? 'animate-pulse' : ''}`} style={{ background: state.color }} />
            {state.label}
          </span>
        </div>

        <div className="flex items-center gap-3">
          <div className="h-1 flex-1 overflow-hidden rounded-full" style={{ background: 'var(--mrd-bg-subtle)' }}>
            {progress != null ? (
              <div className="h-full rounded-full transition-[width] duration-700" style={{ width: `${progress}%`, background: state.color }} />
            ) : null}
          </div>
          <span className="shrink-0 font-mono text-[11px] tabular-nums" style={{ color: 'var(--mrd-text-tertiary)' }}>
            {row.position_ms != null ? formatPlaybackClock(row.position_ms) : '--:--'}
            {row.duration_ms ? ` / ${formatPlaybackClock(row.duration_ms)}` : ''}
          </span>
        </div>

        <div className="flex flex-wrap items-center gap-x-4 gap-y-1 text-xs" style={{ color: 'var(--mrd-text-secondary)' }}>
          <span className="font-medium" style={{ color: 'var(--mrd-text-primary)' }}>
            {row.username ?? '未知用户'}
          </span>
          {viewer ? <span>{viewer}</span> : null}
          {row.ip ? <span className="font-mono tabular-nums">{row.ip}</span> : null}
          <span className="ml-auto flex items-center gap-2">
            {row.account_name ? <span>{row.account_name}</span> : null}
            <span
              className="rounded-full px-2 py-0.5 text-[11px] font-medium"
              style={{ color: delivery.color, background: `color-mix(in srgb, ${delivery.color} 14%, transparent)` }}
            >
              {row.delivery === 'transcode' && row.transcode ? `${delivery.label} · ${row.transcode}` : delivery.label}
            </span>
          </span>
        </div>
      </div>
    </article>
  )
}
