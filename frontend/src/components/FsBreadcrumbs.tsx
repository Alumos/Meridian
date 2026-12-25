import { ChevronRightIcon } from './Icons'
import type { FsBreadcrumb } from '../lib/api'

export function FsBreadcrumbs({
  breadcrumbs,
  onSelect,
  compact = false,
  className = '',
}: {
  breadcrumbs: FsBreadcrumb[]
  onSelect: (path: string) => void
  compact?: boolean
  className?: string
}) {
  return (
    <div className={`flex min-w-0 items-center gap-0.5 overflow-x-auto ${className}`.trim()}>
      {breadcrumbs.map((crumb, idx) => (
        <div key={crumb.id} className="flex shrink-0 items-center gap-0.5">
          {idx > 0 && (
            <ChevronRightIcon
              size={compact ? 12 : 13}
              style={{ color: 'var(--mrd-text-tertiary)' }}
            />
          )}
          <button
            type="button"
            onClick={() => onSelect(crumb.path)}
            className={`cursor-pointer font-medium hover:underline ${
              compact ? 'rounded-md px-1.5 py-0.5 text-[11px]' : 'rounded-lg px-2 py-1 text-xs'
            }`}
            style={{
              color:
                idx === breadcrumbs.length - 1
                  ? 'var(--mrd-text-primary)'
                  : 'var(--mrd-text-secondary)',
            }}
          >
            {crumb.name}
          </button>
        </div>
      ))}
    </div>
  )
}
