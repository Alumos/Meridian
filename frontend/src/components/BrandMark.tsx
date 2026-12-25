/** The Meridian app icon, swapping its light and dark artwork with the active theme. */
export function BrandMark({ className = 'h-9 w-9' }: { className?: string }) {
  return (
    <span
      className={`block shrink-0 overflow-hidden rounded-xl ring-1 ring-[var(--mrd-border-subtle)] ${className}`}
    >
      <img src="/brand/meridian-light-192.png" alt="" className="mrd-brand-light h-full w-full" />
      <img src="/brand/meridian-dark-192.png" alt="" className="mrd-brand-dark h-full w-full" />
    </span>
  )
}
