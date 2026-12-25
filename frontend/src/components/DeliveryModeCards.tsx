import { CheckIcon } from './Icons'
import type { LibraryDeliveryMode } from '../lib/api'

export const LIBRARY_DELIVERY_OPTIONS: {
  id: LibraryDeliveryMode
  title: string
  badge: string
  summary: string
}[] = [
  {
    id: 'strm',
    title: '云端 STRM 索引',
    badge: '115 网盘首选 · 最省硬盘',
    summary:
      '电影本体留在 115 网盘，本地只生成几个字节的 .strm 指路小文件，不占本地大硬盘且播放秒开。',
  },
  {
    id: 'hardlink',
    title: '本地硬链接',
    badge: '本地 / NAS 硬盘首选',
    summary:
      '适合影片已经下载在本地硬盘或 NAS 上。整理时把同一份物理数据同时挂到媒体库目录，不额外占用双倍空间，也不影响做种。',
  },
  {
    id: 'cloud_direct',
    title: '纯云端在线直出',
    badge: '极简零本地文件',
    summary:
      '不在本地硬盘生成任何 .strm 索引文件，由 Meridian 服务端直接读取 115 目录结构并向内置影院 / Infuse 实时提供播放。',
  },
]

export function DeliveryModeCards({
  value,
  onChange,
}: {
  value: LibraryDeliveryMode
  onChange: (next: LibraryDeliveryMode) => void
}) {
  return (
    <div className="grid gap-2.5 md:grid-cols-3">
      {LIBRARY_DELIVERY_OPTIONS.map((opt) => {
        const active = value === opt.id
        return (
          <button
            key={opt.id}
            type="button"
            onClick={() => onChange(opt.id)}
            className="cursor-pointer rounded-2xl border p-3.5 text-left transition-all"
            style={{
              backgroundColor: active ? 'var(--mrd-accent-soft)' : 'var(--mrd-bg-elevated)',
              borderColor: active ? 'var(--mrd-accent)' : 'var(--mrd-border-subtle)',
            }}
          >
            <div className="flex items-center justify-between gap-2">
              <span className="text-xs font-semibold">{opt.title}</span>
              {active && <CheckIcon size={14} style={{ color: 'var(--mrd-accent)' }} />}
            </div>
            <span
              className="mt-1 inline-block rounded-full px-2 py-0.5 text-[10px] font-medium"
              style={{
                backgroundColor: active ? 'var(--mrd-accent)' : 'var(--mrd-bg-subtle)',
                color: active ? '#ffffff' : 'var(--mrd-text-secondary)',
              }}
            >
              {opt.badge}
            </span>
            <p className="mt-2 text-[11px] leading-relaxed" style={{ color: 'var(--mrd-text-secondary)' }}>
              {opt.summary}
            </p>
          </button>
        )
      })}
    </div>
  )
}
