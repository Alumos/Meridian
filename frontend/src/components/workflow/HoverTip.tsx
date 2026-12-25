import type { ReactElement, ReactNode } from 'react'
import { Tooltip } from '@base-ui/react/tooltip'

/** Explanation card shown when hovering a palette item or canvas step. */
export function HoverTip({
  content,
  side = 'right',
  children,
}: {
  content: ReactNode
  side?: 'right' | 'top' | 'bottom' | 'left'
  children: ReactElement
}) {
  return (
    <Tooltip.Root>
      <Tooltip.Trigger delay={300} render={children} />
      <Tooltip.Portal>
        <Tooltip.Positioner side={side} sideOffset={10} className="z-[80]">
          <Tooltip.Popup
            className="max-w-64 rounded-xl border px-3 py-2 text-xs leading-relaxed"
            style={{
              backgroundColor: 'var(--mrd-bg-popover)',
              borderColor: 'var(--mrd-border-subtle)',
              boxShadow: 'var(--mrd-shadow-popover)',
              color: 'var(--mrd-text-secondary)',
            }}
          >
            {content}
          </Tooltip.Popup>
        </Tooltip.Positioner>
      </Tooltip.Portal>
    </Tooltip.Root>
  )
}
