import type { ReactNode } from 'react'
import { Dialog as Base } from '@base-ui/react/dialog'
import { AnimatePresence, motion, useIsPresent } from 'motion/react'
import { Button } from './Button'
import { XIcon } from './Icons'

const WIDTHS = {
  sm: 'max-w-sm',
  md: 'max-w-lg',
  lg: 'max-w-2xl',
  xl: 'max-w-6xl',
}

/**
 * Every modal in the app. Base UI traps focus, locks scrolling and closes only the topmost
 * dialog on Escape; render a nested dialog inside `children` so that stacking works.
 * Mounted conditionally instead of through `open`, wrap it in `AnimatePresence` to fade out.
 */
export function Dialog({
  open = true,
  onClose,
  title,
  subtitle,
  leading,
  actions,
  toolbar,
  footer,
  width = 'md',
  container,
  children,
}: {
  open?: boolean
  onClose: () => void
  title: ReactNode
  subtitle?: ReactNode
  /** An icon or poster before the title. */
  leading?: ReactNode
  /** Controls between the title and the close button. */
  actions?: ReactNode
  /** Stays in view above the scrolling body. */
  toolbar?: ReactNode
  /** Stays in view below the scrolling body. */
  footer?: ReactNode
  width?: keyof typeof WIDTHS
  /** Where to render it: inside the element that may be fullscreen, or it stays hidden behind. */
  container?: HTMLElement
  children?: ReactNode
}) {
  const present = useIsPresent()
  return (
    <Base.Root
      open={open && present}
      onOpenChange={(next) => {
        if (!next) onClose()
      }}
    >
      <AnimatePresence propagate>
        {open ? (
          <Base.Portal keepMounted container={container}>
            <Base.Backdrop
              // Nested dialogs dim what is below them too.
              forceRender
              className="fixed inset-0 z-[130] bg-black/45"
              render={<motion.div initial={{ opacity: 0 }} animate={{ opacity: 1 }} exit={{ opacity: 0 }} transition={{ duration: 0.18 }} />}
            />
            <Base.Viewport className="fixed inset-0 z-[130] flex items-center justify-center p-4">
              <Base.Popup
                className={`flex max-h-[88dvh] w-full flex-col overflow-hidden rounded-[24px] border outline-none ${WIDTHS[width]}`}
                style={{
                  backgroundColor: 'var(--mrd-bg-popover)',
                  borderColor: 'var(--mrd-border-strong)',
                  boxShadow: 'var(--mrd-shadow-popover)',
                }}
                render={
                  <motion.div
                    initial={{ opacity: 0, scale: 0.96, y: 14 }}
                    animate={{ opacity: 1, scale: 1, y: 0, transition: { type: 'spring', bounce: 0.2, duration: 0.4 } }}
                    exit={{ opacity: 0, scale: 0.97, y: 8, transition: { duration: 0.15 } }}
                  />
                }
              >
                <header className="flex items-start gap-3 px-6 pb-4 pt-5">
                  {leading}
                  <div className="min-w-0 flex-1 self-center">
                    <Base.Title className="text-base font-semibold tracking-tight wrap-anywhere">{title}</Base.Title>
                    {subtitle ? (
                      <Base.Description className="mt-0.5 text-xs leading-relaxed" style={{ color: 'var(--mrd-text-secondary)' }}>
                        {subtitle}
                      </Base.Description>
                    ) : null}
                  </div>
                  {actions}
                  <Base.Close
                    aria-label="关闭"
                    className="-mr-1.5 cursor-pointer rounded-xl p-1.5 hover:bg-[var(--mrd-bg-subtle)]"
                    style={{ color: 'var(--mrd-text-secondary)' }}
                  >
                    <XIcon size={16} />
                  </Base.Close>
                </header>
                {toolbar ? <div className="shrink-0 px-6 pb-3">{toolbar}</div> : null}
                <div className={`min-h-0 flex-1 overflow-y-auto px-6 ${footer ? 'pb-2' : 'pb-6'}`}>{children}</div>
                {footer ? <footer className="flex shrink-0 flex-wrap items-center justify-end gap-2 px-6 pb-5 pt-3">{footer}</footer> : null}
              </Base.Popup>
            </Base.Viewport>
          </Base.Portal>
        ) : null}
      </AnimatePresence>
    </Base.Root>
  )
}

/** Title, one explanation and a yes/no. */
export function ConfirmDialog({
  open,
  onClose,
  onConfirm,
  title,
  confirmLabel,
  pending = false,
  danger = false,
  container,
  children,
}: {
  open?: boolean
  onClose: () => void
  onConfirm: () => void
  title: ReactNode
  confirmLabel: ReactNode
  pending?: boolean
  danger?: boolean
  container?: HTMLElement
  children?: ReactNode
}) {
  return (
    <Dialog
      open={open}
      onClose={onClose}
      title={title}
      width="sm"
      container={container}
      footer={
        <>
          <Button onClick={onClose}>取消</Button>
          <Button variant={danger ? 'danger' : 'primary'} disabled={pending} onClick={onConfirm}>
            {confirmLabel}
          </Button>
        </>
      }
    >
      <div className="text-xs leading-relaxed" style={{ color: 'var(--mrd-text-secondary)' }}>
        {children}
      </div>
    </Dialog>
  )
}
