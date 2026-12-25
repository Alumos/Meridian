import type { ComponentProps, CSSProperties } from 'react'
import { createLink } from '@tanstack/react-router'

type Variant = 'primary' | 'tonal' | 'soft' | 'ghost' | 'danger' | 'danger-soft'
type Size = 'sm' | 'md' | 'icon' | 'icon-sm'

const SIZES: Record<Size, string> = {
  sm: 'h-7.5 gap-1 px-2.5 text-[11px]',
  md: 'h-9 gap-1.5 px-3.5 text-xs',
  icon: 'h-9 w-9',
  'icon-sm': 'h-7.5 w-7.5',
}

const COLORS: Record<Variant, CSSProperties> = {
  primary: { backgroundColor: 'var(--mrd-accent)', color: '#fff' },
  tonal: { backgroundColor: 'var(--mrd-accent-soft)', color: 'var(--mrd-accent)' },
  soft: { backgroundColor: 'var(--mrd-bg-subtle)', color: 'var(--mrd-text-primary)' },
  ghost: { color: 'var(--mrd-text-secondary)' },
  danger: { backgroundColor: 'var(--mrd-danger)', color: '#fff' },
  'danger-soft': { backgroundColor: 'var(--mrd-danger-soft)', color: 'var(--mrd-danger)' },
}

function look(variant: Variant, size: Size, className: string) {
  return `inline-flex shrink-0 cursor-pointer items-center justify-center whitespace-nowrap rounded-xl font-medium disabled:cursor-default disabled:opacity-45 ${
    variant === 'ghost' ? 'hover:bg-[var(--mrd-bg-subtle)]' : ''
  } ${SIZES[size]} ${className}`
}

interface LookProps {
  variant?: Variant
  size?: Size
}

/** The one button shape: 36px tall like inputs and segmented controls, so rows line up. */
export function Button({
  variant = 'soft',
  size = 'md',
  className = '',
  style,
  ...props
}: ComponentProps<'button'> & LookProps) {
  return (
    <button type="button" {...props} className={look(variant, size, className)} style={{ ...COLORS[variant], ...style }} />
  )
}

/** A router link that looks like a [`Button`]. */
export const LinkButton = createLink(function LinkButton({
  variant = 'soft',
  size = 'md',
  className = '',
  style,
  ...props
}: ComponentProps<'a'> & LookProps) {
  return <a {...props} className={look(variant, size, className)} style={{ ...COLORS[variant], ...style }} />
})
