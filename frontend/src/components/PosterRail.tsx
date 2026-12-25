import { useEffect, useRef, useState, type ReactNode } from 'react'
import { PosterCard } from './MediaCards'
import type { CinemaItemCard } from '../lib/api'

const PIXELS_PER_SECOND = 26
const RESUME_AFTER_MS = 2500

/**
 * A row of cards that drifts by itself. The drift is one transform animation on the whole strip,
 * so it costs the main thread nothing. Touching, scrolling or tabbing into the row swaps it for the
 * browser's own scrolling at the same position; when that has been still for a moment, it drifts on.
 */
export function DriftRail<T>({
  items,
  itemKey,
  itemClassName,
  bleedClassName = '-mx-4 sm:-mx-7',
  padClassName = 'px-4 sm:px-7',
  renderItem,
}: {
  items: T[]
  itemKey: (item: T) => string
  itemClassName: string
  bleedClassName?: string
  padClassName?: string
  renderItem: (item: T, copy: boolean) => ReactNode
}) {
  const box = useRef<HTMLDivElement>(null)
  const strip = useRef<HTMLDivElement>(null)
  // A row that fits on the screen has nowhere to go.
  const [overflows, setOverflows] = useState(false)

  useEffect(() => {
    const scroller = box.current
    const set = strip.current?.firstElementChild
    if (!scroller || !set) return
    const observer = new ResizeObserver(() =>
      setOverflows(set.getBoundingClientRect().width > scroller.clientWidth),
    )
    observer.observe(scroller)
    observer.observe(set)
    return () => observer.disconnect()
  }, [items.length])

  useEffect(() => {
    if (!overflows || !box.current || !strip.current) return
    return drift(box.current, strip.current)
  }, [overflows, items.length])

  const set = (copy: boolean) => (
    <div className="flex shrink-0" aria-hidden={copy || undefined}>
      {items.map((item) => (
        <div key={itemKey(item)} className={itemClassName}>
          {renderItem(item, copy)}
        </div>
      ))}
    </div>
  )

  return (
    <div
      ref={box}
      // Blurring what is behind every badge on each frame of the drift is wasted work.
      className={`${bleedClassName} overflow-x-auto overscroll-x-contain pb-3 pt-2 [mask-image:linear-gradient(to_right,transparent,#000_1.5rem,#000_calc(100%-1.5rem),transparent)] [scrollbar-width:none] **:backdrop-blur-none! ${overflows ? '' : padClassName}`}
    >
      <div ref={strip} className="flex w-max">
        {set(false)}
        {overflows ? set(true) : null}
      </div>
    </div>
  )
}

export function PosterRail({ cards }: { cards: CinemaItemCard[] }) {
  return (
    <DriftRail
      items={cards}
      itemKey={(card) => card.id}
      itemClassName="w-[clamp(7.5rem,31vw,10.5rem)] shrink-0 pr-3 sm:pr-4"
      renderItem={(card, copy) => (
        <PosterCard card={card} loading="eager" tabIndex={copy ? -1 : undefined} />
      )}
    />
  )
}

/** Starts the drift of `strip`, which holds the same cards twice, and returns how to stop it. */
function drift(scroller: HTMLElement, strip: HTMLElement) {
  const calm = matchMedia('(prefers-reduced-motion: reduce)')
  const events = new AbortController()
  const on = (type: string, listener: (event: Event) => void) =>
    scroller.addEventListener(type, listener, { passive: true, signal: events.signal })
  const setWidth = () => strip.firstElementChild!.getBoundingClientRect().width

  let flow: Animation | null = null
  let width = 0
  let timer = 0
  // Pointer over the row, finger on it, or keyboard focus inside.
  const held = new Set<string>()

  const start = () => {
    if (flow || held.size > 0 || calm.matches) return
    width = setWidth()
    const position = scroller.scrollLeft % width
    flow = strip.animate(
      [{ transform: 'translate3d(0, 0, 0)' }, { transform: `translate3d(${-width}px, 0, 0)` }],
      { duration: (width / PIXELS_PER_SECOND) * 1000, iterations: Infinity },
    )
    flow.currentTime = (position / PIXELS_PER_SECOND) * 1000
    scroller.scrollLeft = 0
  }
  const handOver = () => {
    if (!flow) return
    const position = ((Number(flow.currentTime) / 1000) * PIXELS_PER_SECOND) % width
    flow.cancel()
    flow = null
    // Continue in the second copy where possible, so there is something to scroll back to.
    const later = position + width
    const fits = later <= scroller.scrollWidth - scroller.clientWidth
    scroller.scrollLeft = position < width / 2 && fits ? later : position
  }
  const resumeLater = () => {
    clearTimeout(timer)
    timer = window.setTimeout(start, RESUME_AFTER_MS)
  }
  const release = (what: string) => {
    held.delete(what)
    if (held.size > 0) return
    if (flow) flow.play()
    else resumeLater()
  }

  on('pointerenter', (event) => {
    if ((event as PointerEvent).pointerType !== 'mouse') return
    held.add('pointer')
    flow?.pause()
  })
  on('pointerleave', (event) => {
    if ((event as PointerEvent).pointerType === 'mouse') release('pointer')
  })
  on('touchstart', () => {
    held.add('finger')
    handOver()
  })
  on('touchend', () => release('finger'))
  on('touchcancel', () => release('finger'))
  on('wheel', (event) => {
    const { deltaX, deltaY, shiftKey } = event as WheelEvent
    if (shiftKey || Math.abs(deltaX) > Math.abs(deltaY)) handOver()
  })
  on('focusin', (event) => {
    if (!(event.target as HTMLElement).matches(':focus-visible')) return
    held.add('focus')
    handOver()
  })
  on('focusout', () => {
    if (held.has('focus')) release('focus')
  })
  // Includes the glide after the finger has left.
  on('scroll', () => {
    if (!flow) resumeLater()
  })

  const resized = new ResizeObserver(() => {
    if (!flow || setWidth() === width) return
    handOver()
    start()
  })
  resized.observe(strip.firstElementChild!)
  const calmChanged = () => (calm.matches ? handOver() : start())
  calm.addEventListener('change', calmChanged, { signal: events.signal })

  // Begin with the first card in line with the page, the end of the row peeking in before it.
  scroller.scrollLeft = setWidth() + parseFloat(getComputedStyle(scroller).marginLeft)
  start()
  return () => {
    events.abort()
    resized.disconnect()
    clearTimeout(timer)
    flow?.cancel()
  }
}
