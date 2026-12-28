import { useState } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Button } from './Button'
import { Dialog } from './Dialog'
import { ArrowDownIcon, ArrowUpIcon, SettingsIcon } from './Icons'
import { Switch } from './Switch'
import {
  fetchResourceChannels,
  updateResourceChannels,
  type ChannelConfig,
  type ResourceChannel,
} from '../lib/api'
import { errorText } from '../lib/format'

const channelsKey = ['discover', 'channels']
const LIMITS = [
  ['per_release', '单个资源'],
  ['per_day', '每天'],
  ['per_title', '单部作品'],
] as const

type Limit = (typeof LIMITS)[number][0]

/** Order, switches and spending limits of the search plugins automatic downloads use. */
export function ResourceChannelsButton() {
  const [open, setOpen] = useState(false)
  return (
    <>
      <Button onClick={() => setOpen(true)}>
        <SettingsIcon size={14} />
        <span>资源渠道</span>
      </Button>
      <ResourceChannelsDialog open={open} onClose={() => setOpen(false)} />
    </>
  )
}

function ResourceChannelsDialog({ open, onClose }: { open: boolean; onClose: () => void }) {
  const queryClient = useQueryClient()
  const [draft, setDraft] = useState<ResourceChannel[] | null>(null)
  const query = useQuery({ queryKey: channelsKey, queryFn: fetchResourceChannels, enabled: open })
  const channels = draft ?? query.data ?? []

  const close = () => {
    setDraft(null)
    save.reset()
    onClose()
  }
  const save = useMutation({
    mutationFn: () =>
      updateResourceChannels(
        channels.map(
          ({ slug, enabled, per_release, per_day, per_title, unit }): ChannelConfig => ({
            slug,
            enabled,
            per_release,
            per_day,
            per_title,
            unit,
          }),
        ),
      ),
    onSuccess: (next) => {
      queryClient.setQueryData(channelsKey, next)
      close()
    },
  })

  const change = (index: number, patch: Partial<ResourceChannel>) =>
    setDraft(channels.map((c, i) => (i === index ? { ...c, ...patch } : c)))
  const move = (index: number, to: number) => {
    const next = [...channels]
    next.splice(to, 0, ...next.splice(index, 1))
    setDraft(next)
  }
  const error = query.error ?? save.error

  return (
    <Dialog
      open={open}
      onClose={close}
      title="资源渠道"
      subtitle="画质相近时优先用排在前面的。上限为 0 时只取免费或已解锁的资源"
      footer={
        <>
          <Button onClick={close}>取消</Button>
          <Button variant="primary" disabled={!draft || save.isPending} onClick={() => save.mutate()}>
            保存
          </Button>
        </>
      }
    >
      {error ? (
        <p className="pb-2 text-xs" style={{ color: 'var(--mrd-danger)' }}>
          {errorText(error)}
        </p>
      ) : null}
      {query.data?.length === 0 ? (
        <p className="py-8 text-center text-xs" style={{ color: 'var(--mrd-text-tertiary)' }}>
          没有开启的搜索插件
        </p>
      ) : null}
      <ul className="space-y-2.5">
        {channels.map((c, i) => (
          <li
            key={c.slug}
            className="rounded-2xl border p-3.5"
            style={{ borderColor: 'var(--mrd-border-subtle)', backgroundColor: 'var(--mrd-bg-subtle)' }}
          >
            <div className="flex items-center gap-2.5">
              <span className="w-4 text-center text-xs tabular-nums" style={{ color: 'var(--mrd-text-tertiary)' }}>
                {i + 1}
              </span>
              <span className="min-w-0 flex-1 truncate text-sm font-medium">{c.name}</span>
              {channels.length > 1 ? (
                <span className="flex">
                  <Button size="icon-sm" variant="ghost" disabled={i === 0} aria-label={`把${c.name}往前移`} onClick={() => move(i, i - 1)}>
                    <ArrowUpIcon size={14} />
                  </Button>
                  <Button
                    size="icon-sm"
                    variant="ghost"
                    disabled={i === channels.length - 1}
                    aria-label={`把${c.name}往后移`}
                    onClick={() => move(i, i + 1)}
                  >
                    <ArrowDownIcon size={14} />
                  </Button>
                </span>
              ) : null}
              <Switch checked={c.enabled} onChange={(enabled) => change(i, { enabled })} label={`使用${c.name}`} />
            </div>
            <div
              className="mt-3 grid grid-cols-2 gap-2.5 transition-opacity sm:grid-cols-4"
              style={{ opacity: c.enabled ? 1 : 0.45 }}
            >
              <label className="min-w-0 text-[11px]" style={{ color: 'var(--mrd-text-secondary)' }}>
                <span className="block truncate pb-1">货币名称</span>
                <input
                  value={c.unit}
                  maxLength={8}
                  disabled={!c.enabled}
                  placeholder="积分"
                  onChange={(e) => change(i, { unit: e.target.value })}
                  className="mrd-input w-full px-2.5 py-1.5 text-xs"
                />
              </label>
              {LIMITS.map(([field, label]) => (
                <LimitField
                  key={field}
                  label={field === 'per_day' && c.spent > 0 ? `${label} · 已用 ${c.spent}` : label}
                  value={c[field]}
                  optional={field === 'per_title'}
                  disabled={!c.enabled}
                  onChange={(value) => change(i, { [field]: value } as Partial<Record<Limit, number>>)}
                />
              ))}
            </div>
          </li>
        ))}
      </ul>
    </Dialog>
  )
}

function LimitField({
  label,
  value,
  optional,
  disabled,
  onChange,
}: {
  label: string
  value: number | null
  optional: boolean
  disabled: boolean
  onChange: (value: number | null) => void
}) {
  return (
    <label className="min-w-0 text-[11px]" style={{ color: 'var(--mrd-text-secondary)' }}>
      <span className="block truncate pb-1">{label}</span>
      <input
        type="number"
        min={0}
        max={100_000}
        inputMode="numeric"
        disabled={disabled}
        value={value ?? ''}
        placeholder={optional ? '不限' : '0'}
        onChange={(e) => {
          const n = Number.parseInt(e.target.value, 10)
          if (Number.isFinite(n)) onChange(Math.min(Math.max(n, 0), 100_000))
          else onChange(optional ? null : 0)
        }}
        className="mrd-input w-full px-2.5 py-1.5 text-xs tabular-nums"
      />
    </label>
  )
}
