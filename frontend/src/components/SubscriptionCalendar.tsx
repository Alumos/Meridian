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

/** Month grid (Monday first) of tracked series episodes by air date. */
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
    const map = new Map<string, CalendarEntry[]>()
    for (const e of query.data?.entries ?? []) {
      const list = map.get(e.date)
      if (list) list.push(e)
      else map.set(e.date, [e])
    }
    return map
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
        <div className="grid grid-cols-7 gap-1.5">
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
                    title={`${e.title} 第 ${e.season_number} 季第 ${e.episode_number} 集${e.episode_name ? ` · ${e.episode_name}` : ''} · ${STATUS_STYLE[e.status].label}`}
                    className="truncate rounded-md px-1.5 py-0.5 text-[10.5px] font-medium leading-snug"
                    style={{ color: STATUS_STYLE[e.status].color, backgroundColor: STATUS_STYLE[e.status].bg }}
                  >
                    {e.title} S{pad(e.season_number)}E{pad(e.episode_number)}
                  </span>
                ))}
              </div>
            )
          })}
        </div>
      )}
    </div>
  )
}
