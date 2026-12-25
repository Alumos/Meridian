import { CheckIcon } from './Icons'
import type { OfficialPreset } from '../lib/api'

export function PresetOptionGrid({
  options,
  selectedId,
  onSelect,
  showHighlights = false,
  compact = false,
}: {
  options: OfficialPreset[]
  selectedId: string
  onSelect: (option: OfficialPreset) => void
  showHighlights?: boolean
  compact?: boolean
}) {
  const cols = options.length >= 4 ? 'sm:grid-cols-2 lg:grid-cols-4' : 'sm:grid-cols-3'
  return (
    <div className={`grid ${compact ? 'gap-2.5' : 'gap-3'} ${cols}`}>
      {options.map((opt) => {
        const active = selectedId === opt.id
        return (
          <button
            key={opt.id}
            type="button"
            onClick={() => onSelect(opt)}
            className="cursor-pointer rounded-2xl border p-3.5 text-left transition-all"
            style={{
              backgroundColor: active ? 'var(--mrd-accent-soft)' : 'var(--mrd-bg-subtle)',
              borderColor: active ? 'var(--mrd-accent)' : 'var(--mrd-border-subtle)',
            }}
          >
            <div className="flex items-center justify-between gap-1">
              <span className="text-xs font-semibold">{opt.title}</span>
              {active && <CheckIcon size={14} style={{ color: 'var(--mrd-accent)' }} />}
            </div>
            <p
              className={`${compact ? 'mt-1' : 'mt-1.5'} text-[11px] leading-relaxed`}
              style={{ color: 'var(--mrd-text-secondary)' }}
            >
              {opt.subtitle}
            </p>
            {showHighlights && (
              <div className="mt-2 flex flex-wrap gap-1">
                {opt.highlights.slice(0, 2).map((h) => (
                  <span
                    key={h}
                    className="rounded-md px-1.5 py-0.5 text-[10px]"
                    style={{ backgroundColor: 'var(--mrd-bg-elevated)', color: 'var(--mrd-text-tertiary)' }}
                  >
                    {h}
                  </span>
                ))}
              </div>
            )}
          </button>
        )
      })}
    </div>
  )
}
