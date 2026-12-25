import { Select } from '@base-ui/react/select'
import { CheckIcon, ChevronDownIcon } from './Icons'

export interface GlassSelectOption {
  value: string
  label: string
  description?: string
  badge?: string
  group?: string
}

export function GlassSelect({
  value,
  onChange,
  options,
  placeholder = '请选择…',
  ariaLabel,
  size = 'md',
}: {
  value: string
  onChange: (value: string) => void
  options: GlassSelectOption[]
  placeholder?: string
  ariaLabel?: string
  size?: 'md' | 'sm'
}) {
  const itemLabels = options.map((opt) => ({
    value: opt.value,
    label: opt.badge ? `${opt.label}（${opt.badge}）` : opt.label,
  }))

  const grouped = new Map<string, GlassSelectOption[]>()
  for (const opt of options) {
    const key = opt.group ?? '全部选项'
    const bucket = grouped.get(key)
    if (bucket) {
      bucket.push(opt)
    } else {
      grouped.set(key, [opt])
    }
  }

  return (
    <Select.Root
      value={value}
      onValueChange={(next) => {
        if (typeof next === 'string') onChange(next)
      }}
      items={itemLabels}
    >
      <Select.Trigger
        aria-label={ariaLabel}
        className={`mrd-input ${size === 'sm' ? 'mrd-input-sm ' : ''}flex w-full cursor-pointer items-center justify-between gap-2 text-left text-xs`}
      >
        <Select.Value placeholder={placeholder} className="truncate font-medium" />
        <Select.Icon className="shrink-0 opacity-60">
          <ChevronDownIcon size={15} />
        </Select.Icon>
      </Select.Trigger>

      <Select.Portal>
        <Select.Positioner
          alignItemWithTrigger={false}
          side="bottom"
          sideOffset={6}
          align="start"
          className="z-[150]"
        >
          <Select.Popup
            className="mrd-popup max-h-72 min-w-[var(--anchor-width)] max-w-sm overflow-y-auto p-1.5"
          >
            <Select.List className="space-y-1">
              {Array.from(grouped.entries()).map(([groupName, groupOptions]) => (
                <Select.Group key={groupName} className="space-y-0.5">
                  {grouped.size > 1 && (
                    <Select.GroupLabel
                      className="px-2.5 pb-1 pt-2 text-[10px] font-semibold uppercase tracking-wider"
                      style={{ color: 'var(--mrd-text-tertiary)' }}
                    >
                      {groupName}
                    </Select.GroupLabel>
                  )}
                  {groupOptions.map((opt) => (
                    <Select.Item
                      key={opt.value}
                      value={opt.value}
                      className="flex cursor-pointer items-center justify-between gap-2 rounded-xl px-2.5 py-2 text-xs outline-none transition-colors data-[highlighted]:bg-[var(--mrd-bg-subtle)] data-[selected]:bg-[var(--mrd-accent-soft)]"
                    >
                      <div className="min-w-0 flex-1">
                        <div className="flex items-center gap-1.5">
                          <Select.ItemText className="truncate font-medium">
                            {opt.label}
                          </Select.ItemText>
                          {opt.badge && (
                            <span
                              className="shrink-0 rounded-md px-1.5 py-0.5 font-mono text-[10px]"
                              style={{
                                backgroundColor: 'var(--mrd-bg-subtle)',
                                color: 'var(--mrd-text-secondary)',
                              }}
                            >
                              {opt.badge}
                            </span>
                          )}
                        </div>
                        {opt.description && (
                          <p
                            className="mt-0.5 truncate text-[11px]"
                            style={{ color: 'var(--mrd-text-secondary)' }}
                          >
                            {opt.description}
                          </p>
                        )}
                      </div>
                      <Select.ItemIndicator
                        className="shrink-0"
                        style={{ color: 'var(--mrd-accent)' }}
                      >
                        <CheckIcon size={14} />
                      </Select.ItemIndicator>
                    </Select.Item>
                  ))}
                </Select.Group>
              ))}
            </Select.List>
          </Select.Popup>
        </Select.Positioner>
      </Select.Portal>
    </Select.Root>
  )
}
