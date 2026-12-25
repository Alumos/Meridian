import { Link, type LinkProps } from '@tanstack/react-router'
import { useQuery } from '@tanstack/react-query'
import type { ReactNode } from 'react'
import { LinkButton } from './Button'
import { fetchSystemUsage, formatBytes, type StorageAccountSummary, type SystemUsage } from '../lib/api'

/** How often the server takes a CPU reading, and how many it keeps. */
const REFRESH_MS = 5000
const HISTORY = 60

/** Polled only while the dashboard is on screen. */
export function useSystemUsage() {
  return useQuery({ queryKey: ['system', 'usage'], queryFn: fetchSystemUsage, refetchInterval: REFRESH_MS }).data
}

export function formatUptime(seconds: number) {
  const days = Math.floor(seconds / 86_400)
  const hours = Math.floor((seconds % 86_400) / 3600)
  if (days > 0) return hours > 0 ? `${days} 天 ${hours} 小时` : `${days} 天`
  return hours > 0 ? `${hours} 小时` : `${Math.max(1, Math.floor(seconds / 60))} 分钟`
}

const percent = (value: number | null | undefined) =>
  value == null ? '—' : value < 10 ? value.toFixed(1) : value.toFixed(0)

const mix = (strength: number) => `color-mix(in oklab, var(--mrd-accent) ${strength}%, transparent)`

export function Card({
  title,
  to,
  className = '',
  children,
}: {
  title: string
  to?: LinkProps['to']
  className?: string
  children: ReactNode
}) {
  return (
    <section className={`mrd-surface flex min-w-0 flex-col rounded-[22px] p-5 ${className}`}>
      <div className="mb-4 flex items-center justify-between">
        <h2 className="text-sm font-semibold">{title}</h2>
        {to ? (
          <Link to={to} className="text-xs font-medium" style={{ color: 'var(--mrd-accent)' }}>
            全部
          </Link>
        ) : null}
      </div>
      {children}
    </section>
  )
}

function Meter({ value, color = 'var(--mrd-accent)' }: { value: number; color?: string }) {
  return (
    <div className="h-1.5 overflow-hidden rounded-full" style={{ backgroundColor: 'var(--mrd-bg-subtle)' }}>
      <div
        className="h-full origin-left rounded-full transition-transform duration-700"
        style={{ backgroundColor: color, transform: `scaleX(${Math.min(1, Math.max(0.01, value))})` }}
      />
    </div>
  )
}

export function LibraryTotals({
  items,
}: {
  items: { label: string; value: string; unit?: string; to: LinkProps['to'] }[]
}) {
  return (
    <section className="mrd-surface grid grid-cols-6 gap-1 rounded-[22px] p-2 md:grid-cols-5">
      {items.map((item, i) => (
        <Link
          key={item.label}
          to={item.to}
          className={`min-w-0 rounded-2xl px-3 py-3 transition-colors hover:bg-[var(--mrd-bg-subtle)] sm:px-4 md:col-span-1 ${i < 3 ? 'col-span-2' : 'col-span-3'}`}
        >
          <p className="text-xs" style={{ color: 'var(--mrd-text-secondary)' }}>
            {item.label}
          </p>
          <p className="mt-1 truncate text-[clamp(1.125rem,5.6vw,1.5rem)]/8 font-semibold tabular-nums tracking-tight lg:text-[28px]/8">
            {item.value}
            {item.unit ? (
              <span className="ml-1 text-sm font-medium" style={{ color: 'var(--mrd-text-tertiary)' }}>
                {item.unit}
              </span>
            ) : null}
          </p>
        </Link>
      ))}
    </section>
  )
}

export function CpuCard({ usage }: { usage: SystemUsage | undefined }) {
  const now = usage?.cpu.at(-1)
  return (
    <Card title="CPU">
      <div className="flex gap-8">
        <Figure label="Meridian" color="var(--mrd-accent)" value={percent(now?.process)} unit="%" />
        <Figure label="整机" color="var(--mrd-text-tertiary)" value={percent(now?.host)} unit="%" />
      </div>
      <CpuChart history={usage?.cpu ?? []} reading={usage?.cpu_readings} />
    </Card>
  )
}

function Figure({ label, color, value, unit }: { label: string; color: string; value: string; unit: string }) {
  return (
    <div>
      <p className="flex items-center gap-1.5 text-xs" style={{ color: 'var(--mrd-text-secondary)' }}>
        <span className="h-1.5 w-1.5 rounded-full" style={{ backgroundColor: color }} />
        {label}
      </p>
      <p className="mt-0.5 text-2xl font-semibold tabular-nums tracking-tight">
        {value}
        {value === '—' ? null : (
          <span className="ml-0.5 text-sm font-medium" style={{ color: 'var(--mrd-text-tertiary)' }}>
            {unit}
          </span>
        )}
      </p>
    </div>
  )
}

/** Newest reading on the right. Each new one slides in over the time until the next. */
function CpuChart({ history, reading }: { history: SystemUsage['cpu']; reading: number | undefined }) {
  const top = Math.max(20, ...history.map((r) => r.host)) * 1.15
  const line = (pick: (load: SystemUsage['cpu'][number]) => number) =>
    history
      .map((r, i) => `${i === 0 ? 'M' : 'L'}${HISTORY - history.length + i},${(100 - (pick(r) / top) * 100).toFixed(2)}`)
      .join('')
  const host = line((r) => r.host)

  return (
    <div className="relative mt-4 min-h-20 flex-1 overflow-hidden rounded-xl" style={{ backgroundColor: 'var(--mrd-bg-subtle)' }} aria-hidden>
      {history.length > 1 ? (
        <svg
          key={reading}
          viewBox={`0 0 ${HISTORY - 1} 100`}
          preserveAspectRatio="none"
          className="mrd-chart-slide absolute inset-0 h-full w-full"
          style={{ animationDuration: `${REFRESH_MS}ms` }}
          fill="none"
        >
          <path d={`${host}V100H${HISTORY - history.length}Z`} fill="var(--mrd-text-tertiary)" opacity={0.14} />
          <path d={host} stroke="var(--mrd-text-tertiary)" strokeWidth={1.5} vectorEffect="non-scaling-stroke" />
          <path d={line((r) => r.process)} stroke="var(--mrd-accent)" strokeWidth={2} vectorEffect="non-scaling-stroke" />
        </svg>
      ) : null}
    </div>
  )
}

export function MemoryCard({ usage }: { usage: SystemUsage | undefined }) {
  const containers = usage?.containers ?? []
  const total = containers.reduce((sum, c) => sum + c.bytes, 0)
  const host = usage?.host_memory
  const shades = [mix(100), mix(58), mix(28)]

  return (
    <Card title="内存">
      <p className="text-2xl font-semibold tabular-nums tracking-tight">{total > 0 ? formatBytes(total) : '—'}</p>
      <div className="mt-3 flex h-2.5 gap-0.5 overflow-hidden rounded-full" style={{ backgroundColor: 'var(--mrd-bg-subtle)' }}>
        {containers.map((c, i) => (
          <span key={c.name} className="min-w-1" style={{ flexGrow: c.bytes, backgroundColor: shades[i] }} />
        ))}
      </div>
      <dl className="mt-3 space-y-1.5 text-xs">
        {containers.map((c, i) => (
          <div key={c.name} className="flex items-center gap-2">
            <span className="h-2 w-2 rounded-full" style={{ backgroundColor: shades[i] }} />
            <dt>{c.name}</dt>
            <dd className="ml-auto tabular-nums" style={{ color: 'var(--mrd-text-secondary)' }}>
              {formatBytes(c.bytes)}
            </dd>
          </div>
        ))}
      </dl>
      {host ? (
        <div className="mt-auto space-y-1.5 pt-4 text-xs">
          <div className="flex justify-between">
            <span>整机</span>
            <span className="tabular-nums" style={{ color: 'var(--mrd-text-secondary)' }}>
              {formatBytes(host.total - host.free)} / {formatBytes(host.total)}
            </span>
          </div>
          <Meter value={1 - host.free / host.total} color="var(--mrd-text-tertiary)" />
        </div>
      ) : null}
    </Card>
  )
}

function accountState(account: StorageAccountSummary) {
  if (!account.enabled) return { label: '已停用', color: 'var(--mrd-text-tertiary)' }
  if (account.guard_state === 'closed') return { label: '正常', color: 'var(--mrd-success)' }
  if (account.guard_state === 'half_open') return { label: '试探中', color: 'var(--mrd-warning)' }
  return { label: '风控中', color: 'var(--mrd-danger)' }
}

export function AccountsCard({
  accounts,
  traffic,
  className,
}: {
  accounts: StorageAccountSummary[] | undefined
  traffic: Record<string, number> | undefined
  className?: string
}) {
  if (accounts?.length === 0) {
    return (
      <Card title="网盘账号" className={className}>
        <div className="flex flex-1 items-center justify-center py-6">
          <LinkButton variant="tonal" to="/storage">
            添加 115 账号
          </LinkButton>
        </div>
      </Card>
    )
  }
  // The ones that need a look come first.
  const urgency = (a: StorageAccountSummary) => (!a.enabled ? 2 : a.guard_state === 'closed' ? 1 : 0)
  const rows = [...(accounts ?? [])].sort((a, b) => urgency(a) - urgency(b)).slice(0, 5)
  return (
    <Card title="网盘账号" to="/storage" className={className}>
      <ul className="space-y-3.5">
        {rows.map((account) => {
          const state = accountState(account)
          const limit = account.daily_traffic_limit_bytes
          const served = traffic?.[account.id] ?? 0
          const blocked = account.enabled && account.guard_state !== 'closed'
          return (
            <li key={account.id} className="flex items-start gap-3">
              <span className="mt-1.5 h-2 w-2 shrink-0 rounded-full" style={{ backgroundColor: state.color }} />
              <div className="min-w-0 flex-1">
                <div className="flex items-baseline justify-between gap-3">
                  <span className="truncate text-sm font-medium">{account.display_name}</span>
                  <span className="shrink-0 text-xs font-medium" style={{ color: state.color }}>
                    {state.label}
                  </span>
                </div>
                <p className="mt-0.5 text-xs tabular-nums" style={{ color: 'var(--mrd-text-tertiary)' }}>
                  {blocked && account.guard_reason
                    ? account.guard_reason
                    : `今日播放 ${formatBytes(served)}${limit ? ` / ${formatBytes(limit)}` : ''}`}
                </p>
              </div>
            </li>
          )
        })}
      </ul>
    </Card>
  )
}

export function DisksCard({ disks }: { disks: SystemUsage['disks'] }) {
  return (
    <Card title="磁盘">
      <div className="space-y-4">
        {disks.map((disk) => {
          const free = disk.free / disk.total
          return (
            <div key={disk.folders.join()} className="space-y-1.5 text-xs">
              <div className="flex items-baseline justify-between gap-3">
                <span className="min-w-0 truncate">{disk.folders.join(' · ')}</span>
                <span className="shrink-0 tabular-nums" style={{ color: 'var(--mrd-text-secondary)' }}>
                  剩余 {formatBytes(disk.free)} / {formatBytes(disk.total)}
                </span>
              </div>
              <Meter
                value={1 - free}
                color={free < 0.05 ? 'var(--mrd-danger)' : free < 0.1 ? 'var(--mrd-warning)' : undefined}
              />
            </div>
          )
        })}
      </div>
    </Card>
  )
}
