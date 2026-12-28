import { useMemo, useState } from 'react'
import { useQuery } from '@tanstack/react-query'
import { Button } from './Button'
import { ChevronRightIcon } from './Icons'
import { fetchSubscriptionCalendar, type CalendarEntry, type CalendarEpisodeStatus } from '../lib/api'

const WEEKDAYS = ['一', '二', '三', '四', '五', '六', '日']

const STATUS_STYLE: Record<CalendarEpisodeStatus, { label: string; color: string; bg: string }> = {
  in_library: { label: '已入库', color: '#1f9d55', bg: 'rgba(48, 209, 88, 0.14)' },
  missing: { label: '缺失', color: '#c26a00', bg: 'rgba(255, 159, 10, 0.16)' },
  upcoming: { label: '未播出', color: 'var(--mrd-text-secondary)', bg: 'var(--mrd-bg-subtle)' },
}

const pad = (n: number) => String(n).padStart(2, '0')
const ymd = (d: Date) => `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}`

type Airing = CalendarEntry & { last_episode: number }

/** Episodes of a series that air on the same day and share a status, as one entry. */
function airings(entries: CalendarEntry[]) {
  const merged: Airing[] = []
  for (const e of [...entries].sort((a, b) => a.episode_number - b.episode_number)) {
    const same = merged.find(
      (m) =>
        m.subscription_id === e.subscription_id &&
        m.season_number === e.season_number &&
        m.status === e.status &&
        m.last_episode + 1 === e.episode_number,
    )
    if (same) same.last_episode = e.episode_number
    else merged.push({ ...e, last_episode: e.episode_number })
  }
  return merged
}

const episodesOf = (a: Airing) =>
  a.last_episode === a.episode_number ? `${a.episode_number}` : `${a.episode_number}–${a.last_episode}`

/** Tracked series by air date: a month grid (Monday first), or a list of days on a phone. */
export function SubscriptionCalendar() {
  const [cursor, setCursor] = useState(() => {
    const now = new Date()
    return new Date(now.getFullYear(), now.getMonth(), 1)
  })

  const monthStart = cursor
  const monthEnd = new Date(cursor.getFullYear(), cursor.getMonth() + 1, 0)
  const from = ymd(monthStart)
  const to = ymd(monthEnd)

  const query = useQuery({
    queryKey: ['discover', 'calendar', from, to],
    queryFn: () => fetchSubscriptionCalendar(from, to),
  })

  const byDate = useMemo(() => {
    const days = new Map<string, CalendarEntry[]>()
    for (const e of query.data?.entries ?? []) {
      const list = days.get(e.date)
      if (list) list.push(e)
      else days.set(e.date, [e])
    }
    return new Map([...days].map(([date, entries]) => [date, airings(entries)]))
  }, [query.data])

  const cells = useMemo(() => {
    const lead = (monthStart.getDay() + 6) % 7
    const days: (Date | null)[] = Array.from({ length: lead }, () => null)
    for (let d = 1; d <= monthEnd.getDate(); d += 1) {
      days.push(new Date(monthStart.getFullYear(), monthStart.getMonth(), d))
    }
    while (days.length % 7 !== 0) days.push(null)
    return days
  }, [monthStart, monthEnd])

  const counts = useMemo(() => {
    const c: Record<CalendarEpisodeStatus, number> = { in_library: 0, missing: 0, upcoming: 0 }
    for (const e of query.data?.entries ?? []) c[e.status] += 1
    return c
  }, [query.data])

  const today = query.data?.today ?? ymd(new Date())
  const shift = (months: number) =>
    setCursor((prev) => new Date(prev.getFullYear(), prev.getMonth() + months, 1))

  return (
    <div className="mrd-surface rounded-[24px] p-4 md:p-5">
      <div className="mb-4 flex flex-wrap items-center justify-between gap-3">
        <div className="flex items-center gap-1">
          <Button variant="ghost" size="icon-sm" aria-label="上个月" onClick={() => shift(-1)}>
            <ChevronRightIcon size={15} style={{ transform: 'rotate(180deg)' }} />
          </Button>
          <h3 className="min-w-[108px] text-center text-sm font-semibold tabular-nums">
            {monthStart.getFullYear()} 年 {monthStart.getMonth() + 1} 月
          </h3>
          <Button variant="ghost" size="icon-sm" aria-label="下个月" onClick={() => shift(1)}>
            <ChevronRightIcon size={15} />
          </Button>
        </div>
        <div className="flex flex-wrap gap-2">
          {(Object.keys(STATUS_STYLE) as CalendarEpisodeStatus[]).map((k) => (
            <span
              key={k}
              className="rounded-full px-2.5 py-0.5 text-[11px] font-medium tabular-nums"
              style={{ color: STATUS_STYLE[k].color, backgroundColor: STATUS_STYLE[k].bg }}
            >
              {STATUS_STYLE[k].label} {counts[k]}
            </span>
          ))}
        </div>
      </div>

      {query.data && !query.data.tmdb_configured ? (
        <p className="py-10 text-center text-xs" style={{ color: 'var(--mrd-text-secondary)' }}>
          需要先在「系统与凭据库」配置 TMDb 密钥
        </p>
      ) : (
        <>
          <ol className="space-y-4 sm:hidden">
            {[...byDate].sort(([a], [b]) => a.localeCompare(b)).map(([date, entries]) => {
              const day = new Date(`${date}T00:00:00`)
              return (
                <li key={date} className="flex gap-4">
                  <div
                    className="w-9 shrink-0 text-center"
                    style={{ color: date === today ? 'var(--mrd-accent)' : 'var(--mrd-text-secondary)' }}
                  >
                    <p className="text-lg font-bold leading-tight tabular-nums">{day.getDate()}</p>
                    <p className="text-[11px]">周{WEEKDAYS[(day.getDay() + 6) % 7]}</p>
                  </div>
                  <ul className="min-w-0 flex-1 space-y-1.5">
                    {entries.map((e) => (
                      <li
                        key={`${e.subscription_id}-${e.season_number}-${e.episode_number}`}
                        className="flex items-baseline gap-2 rounded-xl px-3 py-2 text-xs"
                        style={{ color: STATUS_STYLE[e.status].color, backgroundColor: STATUS_STYLE[e.status].bg }}
                      >
                        <span className="min-w-0 flex-1 truncate font-semibold">{e.title}</span>
                        <span className="shrink-0 tabular-nums">
                          第 {e.season_number} 季 {episodesOf(e)} 集
                        </span>
                      </li>
                    ))}
                  </ul>
                </li>
              )
            })}
            {query.data && byDate.size === 0 ? (
              <li className="py-8 text-center text-xs" style={{ color: 'var(--mrd-text-secondary)' }}>
                这个月没有更新
              </li>
            ) : null}
          </ol>
          <div className="hidden grid-cols-7 gap-1.5 sm:grid">
            {WEEKDAYS.map((w) => (
              <div key={w} className="pb-1 text-center text-[11px] font-medium" style={{ color: 'var(--mrd-text-tertiary)' }}>
                {w}
              </div>
            ))}
            {cells.map((day, i) => {
              if (!day) return <div key={`pad-${i}`} />
              const key = ymd(day)
              const entries = byDate.get(key) ?? []
              const isToday = key === today
              return (
                <div
                  key={key}
                  className="flex min-h-[92px] flex-col gap-1 rounded-xl p-1.5"
                  style={{
                    backgroundColor: 'var(--mrd-bg-subtle)',
                    boxShadow: isToday ? 'inset 0 0 0 1.5px var(--mrd-accent)' : undefined,
                  }}
                >
                  <span
                    className="text-[11px] font-semibold tabular-nums"
                    style={{ color: isToday ? 'var(--mrd-accent)' : 'var(--mrd-text-secondary)' }}
                  >
                    {day.getDate()}
                  </span>
                  {entries.map((e) => (
                    <span
                      key={`${e.subscription_id}-${e.season_number}-${e.episode_number}`}
                      title={`${e.title} 第 ${e.season_number} 季 ${episodesOf(e)} 集，${STATUS_STYLE[e.status].label}`}
                      className="truncate rounded-md px-1.5 py-0.5 text-[10.5px] font-medium leading-snug"
                      style={{ color: STATUS_STYLE[e.status].color, backgroundColor: STATUS_STYLE[e.status].bg }}
                    >
                      {e.title} {episodesOf(e)}
                    </span>
                  ))}
                </div>
              )
            })}
          </div>
        </>
      )}
    </div>
  )
}
