import { useId, type ReactNode } from 'react'
import { motion } from 'motion/react'

export interface SegmentedOption<T extends string> {
  value: T
  label: ReactNode
  icon?: ReactNode
  /** Shown after the label; zero is left out and dims the segment. */
  count?: number
}

/** A row of mutually exclusive choices with one pill that slides to the active one. */
export function Segmented<T extends string>({
  label,
  value,
  options,
  onChange,
  tabs = false,
  tone = 'accent',
  size = 'md',
  stretch = false,
  disabled = false,
  className = '',
}: {
  label: string
  value: T
  options: SegmentedOption<T>[]
  onChange: (value: T) => void
  /** Switches page content, so expose tab semantics instead of toggle buttons. */
  tabs?: boolean
  /** `plain` is the page-level switcher: it sits on the page background, so it brings its own glass. */
  tone?: 'accent' | 'plain'
  size?: 'sm' | 'md'
  stretch?: boolean
  disabled?: boolean
  className?: string
}) {
  const pill = useId()
  const activeColor = tone === 'accent' ? '#fff' : 'var(--mrd-text-primary)'
  return (
    <motion.div
      layoutScroll
      role={tabs ? 'tablist' : 'group'}
      aria-label={label}
      className={`mrd-segmented flex max-w-full gap-0.5 overflow-x-auto rounded-2xl p-1 ${stretch ? 'w-full' : 'w-fit'} ${tone === 'plain' ? 'mrd-glass' : ''} ${className}`}
      style={tone === 'plain' ? undefined : { backgroundColor: 'var(--mrd-bg-subtle)' }}
    >
      {options.map((opt) => {
        const active = opt.value === value
        return (
          <button
            key={opt.value}
            type="button"
            data-segment=""
            {...(tabs ? { role: 'tab', 'aria-selected': active } : { 'aria-pressed': active })}
            disabled={disabled}
            onClick={() => {
              if (!active) onChange(opt.value)
            }}
            className={`relative shrink-0 cursor-pointer whitespace-nowrap rounded-xl font-medium disabled:cursor-default disabled:opacity-45 ${
              size === 'sm' ? 'px-2.5 py-1 text-[11px]' : 'px-3.5 py-1.5 text-xs'
            } ${stretch ? 'flex-1 max-sm:px-2' : ''}`}
            style={{ color: active ? activeColor : 'var(--mrd-text-secondary)' }}
          >
            {active && (
              <motion.span
                layoutId={pill}
                layoutDependency={value}
                transition={{ type: 'spring', bounce: 0.24, duration: 0.5 }}
                className="absolute inset-0 rounded-xl"
                style={
                  tone === 'accent'
                    ? { backgroundColor: 'var(--mrd-accent)', boxShadow: '0 2px 8px -2px rgb(0 0 0 / 0.28)' }
                    : { backgroundColor: 'var(--mrd-bg-subtle)', boxShadow: 'inset 0 0 0 1px var(--mrd-border-strong)' }
                }
              />
            )}
            <span
              className={`relative flex items-center justify-center gap-1.5 ${opt.count === 0 && !active ? 'opacity-45' : ''}`}
            >
              {opt.icon}
              {opt.label}
              {opt.count ? <span className="tabular-nums opacity-60">{opt.count}</span> : null}
            </span>
          </button>
        )
      })}
    </motion.div>
  )
}
