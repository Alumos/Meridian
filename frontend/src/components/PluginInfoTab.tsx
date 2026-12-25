import { useState } from 'react'
import { useQuery } from '@tanstack/react-query'
import { Button } from './Button'
import { CheckIcon, RefreshIcon } from './Icons'
import { ApiClientError, runPluginAction } from '../lib/api'

interface InfoTier {
  id: string
  name: string
  price: string
  original_price?: string | null
  badge?: string | null
  summary?: string | null
  features?: string[]
}

interface InfoQr {
  title?: string | null
  image_data_url?: string | null
  caption?: string | null
}

interface InfoNotice {
  title: string
  body: string
}

interface InfoLink {
  label: string
  url: string
}

interface PluginInfoPayload {
  title?: string | null
  subtitle?: string | null
  badges?: string[]
  tiers?: InfoTier[]
  qr?: InfoQr | null
  steps?: string[]
  notices?: InfoNotice[]
  links?: InfoLink[]
  fetched_at?: string | null
}

export function isSafeHttpsUrl(url?: string | null): url is string {
  return typeof url === 'string' && /^https:\/\//i.test(url.trim())
}

function isSafeRasterDataUrl(url?: string | null): url is string {
  return (
    typeof url === 'string' &&
    /^data:image\/(?:jpeg|png|webp);base64,[A-Za-z0-9+/=]+$/.test(url.trim())
  )
}

/** Generic data-driven info tab rendered from a plugin action's JSON response. */
export function PluginInfoTab({
  instanceId,
  action,
  enabled,
}: {
  instanceId: string
  action: string
  enabled: boolean
}) {
  const [selectedTier, setSelectedTier] = useState<string | null>(null)
  const query = useQuery({
    queryKey: ['plugins', 'info-tab', instanceId, action],
    queryFn: async () => JSON.parse((await runPluginAction(instanceId, action)).message) as PluginInfoPayload,
    enabled,
    staleTime: 5 * 60_000,
    retry: false,
  })

  if (!enabled) return <Note text="请先开启右上角开关启用插件，即可查看此分页内容" />
  if (query.isPending) {
    return (
      <div className="space-y-3 py-2">
        <div className="h-16 animate-pulse rounded-2xl" style={{ backgroundColor: 'var(--mrd-bg-subtle)' }} />
        <div className="grid gap-3 sm:grid-cols-2">
          <div className="h-32 animate-pulse rounded-2xl" style={{ backgroundColor: 'var(--mrd-bg-subtle)' }} />
          <div className="h-32 animate-pulse rounded-2xl" style={{ backgroundColor: 'var(--mrd-bg-subtle)' }} />
        </div>
      </div>
    )
  }
  if (query.isError) {
    const msg = query.error instanceof ApiClientError ? query.error.detail : '加载信息失败'
    return (
      <div className="flex flex-col items-center gap-3 py-10 text-xs" style={{ color: 'var(--mrd-text-secondary)' }}>
        <p className="max-w-md text-center wrap-anywhere">{msg}</p>
        <Button size="sm" variant="tonal" onClick={() => void query.refetch()}>
          <RefreshIcon size={13} />
          <span>重试</span>
        </Button>
      </div>
    )
  }

  const data = query.data
  const tiers = Array.isArray(data.tiers) ? data.tiers : []
  const activeTierId = selectedTier && tiers.some((t) => t.id === selectedTier) ? selectedTier : tiers[0]?.id ?? null
  const links = (data.links ?? []).filter((l) => isSafeHttpsUrl(l.url))
  const qrUrl = isSafeRasterDataUrl(data.qr?.image_data_url) ? data.qr.image_data_url : null

  return (
    <div className="space-y-5">
      <div
        className="flex items-start justify-between gap-3 rounded-2xl p-4"
        style={{ backgroundColor: 'var(--mrd-bg-subtle)' }}
      >
        <div className="min-w-0">
          {data.title && <h3 className="text-sm font-semibold">{data.title}</h3>}
          {data.subtitle && (
            <p className="mt-1 text-xs leading-relaxed" style={{ color: 'var(--mrd-text-secondary)' }}>
              {data.subtitle}
            </p>
          )}
          {(data.badges ?? []).length > 0 && (
            <div className="mt-2 flex flex-wrap gap-1.5">
              {(data.badges ?? []).map((b) => (
                <span
                  key={b}
                  className="rounded-md px-2 py-0.5 text-[11px] font-medium"
                  style={{ backgroundColor: 'var(--mrd-accent-soft)', color: 'var(--mrd-accent)' }}
                >
                  {b}
                </span>
              ))}
            </div>
          )}
        </div>
        <Button
          variant="ghost"
          size="icon-sm"
          disabled={query.isFetching}
          onClick={() => void query.refetch()}
          aria-label="刷新"
          style={{ color: 'var(--mrd-accent)' }}
        >
          <RefreshIcon size={15} className={query.isFetching ? 'animate-spin' : undefined} />
        </Button>
      </div>

      {tiers.length > 0 && (
        <div className="grid gap-3 sm:grid-cols-2">
          {tiers.map((tier) => {
            const active = tier.id === activeTierId
            return (
              <button
                key={tier.id}
                type="button"
                onClick={() => setSelectedTier(tier.id)}
                className="flex cursor-pointer flex-col rounded-2xl border p-4 text-left transition-all"
                style={{
                  backgroundColor: active ? 'var(--mrd-accent-soft)' : 'var(--mrd-bg-subtle)',
                  borderColor: active ? 'var(--mrd-accent)' : 'var(--mrd-border-subtle)',
                }}
              >
                <div className="flex w-full items-start justify-between gap-2">
                  <span className="text-sm font-semibold">{tier.name}</span>
                  {tier.badge && (
                    <span
                      className="shrink-0 rounded-full px-2 py-0.5 text-[10px] font-semibold"
                      style={{
                        backgroundColor: active ? 'var(--mrd-accent)' : 'var(--mrd-bg-popover)',
                        color: active ? '#fff' : 'var(--mrd-text-secondary)',
                      }}
                    >
                      {tier.badge}
                    </span>
                  )}
                </div>
                <div className="mt-2 flex items-baseline gap-2 tabular-nums">
                  <span className="text-2xl font-bold" style={{ color: 'var(--mrd-accent)' }}>
                    {tier.price}
                  </span>
                  {tier.original_price && (
                    <span className="text-xs line-through" style={{ color: 'var(--mrd-text-tertiary)' }}>
                      {tier.original_price}
                    </span>
                  )}
                </div>
                {tier.summary && (
                  <p className="mt-1.5 text-xs" style={{ color: 'var(--mrd-text-secondary)' }}>
                    {tier.summary}
                  </p>
                )}
                {(tier.features ?? []).length > 0 && (
                  <ul className="mt-3 space-y-1.5 text-xs" style={{ color: 'var(--mrd-text-secondary)' }}>
                    {(tier.features ?? []).map((feat) => (
                      <li key={feat} className="flex items-start gap-1.5">
                        <CheckIcon size={13} className="mt-0.5 shrink-0" style={{ color: 'var(--mrd-success)' }} />
                        <span>{feat}</span>
                      </li>
                    ))}
                  </ul>
                )}
              </button>
            )
          })}
        </div>
      )}

      {qrUrl && (
        <div
          className="flex flex-col items-center gap-3 rounded-2xl border p-5 sm:flex-row sm:items-center sm:gap-6"
          style={{ backgroundColor: 'var(--mrd-bg-subtle)', borderColor: 'var(--mrd-border-subtle)' }}
        >
          <div className="shrink-0 rounded-2xl bg-white p-2.5 shadow-sm">
            <img src={qrUrl} alt={data.qr?.title ?? '收款二维码'} className="h-44 w-44 rounded-lg object-contain" />
          </div>
          <div className="min-w-0 flex-1 space-y-2 text-center sm:text-left">
            {data.qr?.title && <p className="text-sm font-semibold">{data.qr.title}</p>}
            {data.qr?.caption && (
              <p className="text-xs leading-relaxed" style={{ color: 'var(--mrd-text-secondary)' }}>
                {data.qr.caption}
              </p>
            )}
            {(data.steps ?? []).length > 0 && (
              <ol className="space-y-1.5 pt-1 text-left text-xs leading-relaxed" style={{ color: 'var(--mrd-text-secondary)' }}>
                {(data.steps ?? []).map((step, i) => (
                  <li key={step} className="flex gap-2">
                    <span
                      className="flex h-4.5 w-4.5 shrink-0 items-center justify-center rounded-full text-[10px] font-semibold tabular-nums"
                      style={{ backgroundColor: 'var(--mrd-accent-soft)', color: 'var(--mrd-accent)' }}
                    >
                      {i + 1}
                    </span>
                    <span>{step}</span>
                  </li>
                ))}
              </ol>
            )}
          </div>
        </div>
      )}

      {!qrUrl && (data.steps ?? []).length > 0 && (
        <ol
          className="space-y-2 rounded-2xl p-4 text-xs leading-relaxed"
          style={{ backgroundColor: 'var(--mrd-bg-subtle)', color: 'var(--mrd-text-secondary)' }}
        >
          {(data.steps ?? []).map((step, i) => (
            <li key={step} className="flex gap-2.5">
              <span
                className="flex h-5 w-5 shrink-0 items-center justify-center rounded-full text-[11px] font-semibold tabular-nums"
                style={{ backgroundColor: 'var(--mrd-accent-soft)', color: 'var(--mrd-accent)' }}
              >
                {i + 1}
              </span>
              <span>{step}</span>
            </li>
          ))}
        </ol>
      )}

      {(data.notices ?? []).length > 0 && (
        <div className="space-y-2.5">
          {(data.notices ?? []).map((n) => (
            <div
              key={n.title}
              className="rounded-2xl border px-4 py-3 text-xs leading-relaxed"
              style={{ backgroundColor: 'var(--mrd-bg-subtle)', borderColor: 'var(--mrd-border-subtle)' }}
            >
              <p className="font-semibold">{n.title}</p>
              <p className="mt-1" style={{ color: 'var(--mrd-text-secondary)' }}>
                {n.body}
              </p>
            </div>
          ))}
        </div>
      )}

      {links.length > 0 && (
        <div className="flex flex-wrap gap-2">
          {links.map((l) => (
            <a
              key={l.url}
              href={l.url}
              target="_blank"
              rel="noopener noreferrer"
              className="inline-flex items-center gap-1.5 rounded-xl border px-3.5 py-2 text-xs font-medium transition-opacity hover:opacity-85"
              style={{
                backgroundColor: 'var(--mrd-accent-soft)',
                borderColor: 'var(--mrd-border-subtle)',
                color: 'var(--mrd-accent)',
              }}
            >
              <span>{l.label}</span>
              <span aria-hidden="true">↗</span>
            </a>
          ))}
        </div>
      )}

      {data.fetched_at && (
        <p className="text-right text-[11px]" style={{ color: 'var(--mrd-text-tertiary)' }}>
          {data.fetched_at}
        </p>
      )}
    </div>
  )
}

function Note({ text }: { text: string }) {
  return (
    <p className="py-10 text-center text-xs" style={{ color: 'var(--mrd-text-secondary)' }}>
      {text}
    </p>
  )
}
