import { useEffect, useRef } from 'react'
import { fetchDanmaku, type DanmakuComment, type DanmakuStatus } from '../lib/api'
import { panelMode, toPixels, type DanmakuOptions } from '../lib/danmakuOptions'

const WINDOW_MS = 120_000
const PREFETCH_MS = 20_000
const FIXED_MS = 4_000
const RETRY_MS = 30_000
const LANE_GAP = 24
// Room for the player controls and subtitles.
const BOTTOM_MARGIN = 64
const BOTTOM_ROWS = 2

interface Active {
  c: DanmakuComment
  start: number
  width: number
  lane: number
}

function firstAfter(list: DanmakuComment[], time: number) {
  let lo = 0
  let hi = list.length
  while (lo < hi) {
    const mid = (lo + hi) >> 1
    if (list[mid].time_ms <= time) lo = mid + 1
    else hi = mid
  }
  return lo
}

function isDark(color: number) {
  const r = (color >> 16) & 0xff
  const g = (color >> 8) & 0xff
  const b = color & 0xff
  return r * 0.299 + g * 0.587 + b * 0.114 < 60
}

/** Bullet comments drawn over the picture of `video`, following its playback position. */
export function DanmakuLayer({
  video,
  mediaFileId,
  options,
  onStatus,
}: {
  video: HTMLVideoElement
  mediaFileId: string
  options: DanmakuOptions
  onStatus: (status: DanmakuStatus) => void
}) {
  const canvasRef = useRef<HTMLCanvasElement | null>(null)
  const onStatusRef = useRef(onStatus)
  const optionsRef = useRef(options)
  // Set while comments are running: lays them out again with the current options.
  const layoutRef = useRef<(() => void) | null>(null)
  const { visible } = options

  useEffect(() => {
    onStatusRef.current = onStatus
  }, [onStatus])

  useEffect(() => {
    optionsRef.current = options
    layoutRef.current?.()
  }, [options])

  useEffect(() => {
    const canvas = canvasRef.current
    const ctx = canvas?.getContext('2d')
    if (!visible || !canvas || !ctx) return

    let cancelled = false
    let stopped = false
    const windows = new Map<number, DanmakuComment[]>()
    const pending = new Set<number>()
    const timers: number[] = []

    const load = (start: number) => {
      if (stopped || windows.has(start) || pending.has(start)) return
      if (Number.isFinite(video.duration) && start >= video.duration * 1000) return
      pending.add(start)
      const retryLater = () => {
        timers.push(window.setTimeout(() => pending.delete(start), RETRY_MS))
      }
      fetchDanmaku(mediaFileId, start)
        .then((res) => {
          if (cancelled) return
          onStatusRef.current(res.status)
          if (res.status === 'disabled' || res.status === 'unmatched') {
            stopped = true
          } else if (res.status === 'ready') {
            windows.set(res.start_ms, res.comments)
            pending.delete(start)
            if (res.start_ms <= last) last = -1
          } else {
            retryLater()
          }
        })
        .catch(() => {
          if (!cancelled) retryLater()
        })
    }

    // Film time of the last frame; -1 fills the screen again.
    let last = -1
    let w = 0
    let h = 0
    let dpr = 1
    let font = 24
    let laneH = 30
    let top = 0
    let lanes = 1
    let bottomRows = 0
    let scrollMs = 0
    let fontSpec = ''
    let active: Active[] = []
    let scrollLanes: (Active | null)[] = []
    let topLanes: number[] = []
    let bottomLanes: number[] = []

    const resize = () => {
      const parent = canvas.parentElement
      if (!parent) return
      const rect = video.getBoundingClientRect()
      const base = parent.getBoundingClientRect()
      // Cover the picture only, not the letterbox bars around it.
      const scale =
        video.videoWidth > 0 && video.videoHeight > 0
          ? Math.min(rect.width / video.videoWidth, rect.height / video.videoHeight)
          : 0
      w = scale > 0 ? video.videoWidth * scale : rect.width
      h = scale > 0 ? video.videoHeight * scale : rect.height
      canvas.style.left = `${rect.left - base.left + (rect.width - w) / 2}px`
      canvas.style.top = `${rect.top - base.top + (rect.height - h) / 2}px`
      canvas.style.width = `${w}px`
      canvas.style.height = `${h}px`
      dpr = window.devicePixelRatio || 1
      canvas.width = Math.max(1, Math.round(w * dpr))
      canvas.height = Math.max(1, Math.round(h * dpr))
      const { margin, fontSize, speed, synchronousPlayback } = optionsRef.current
      font = Math.round(Math.min(48, Math.max(12, toPixels(fontSize, h))))
      laneH = Math.round(font * 1.35)
      // Scrolling and top comments share the upper rows; bottom comments get what is
      // left above the player controls, so the two never overlap.
      top = toPixels(margin[0], h)
      const floor = Math.min(h - toPixels(margin[1], h), h - BOTTOM_MARGIN - BOTTOM_ROWS * laneH)
      lanes = Math.max(1, Math.floor((floor - top) / laneH))
      bottomRows = Math.max(0, Math.floor((h - BOTTOM_MARGIN - top - lanes * laneH) / laneH))
      // Comments move in film time, so a faster film needs them to last longer.
      scrollMs = speed * 1000 * (synchronousPlayback ? 1 : video.playbackRate)
      fontSpec = `600 ${font}px -apple-system, "PingFang SC", "Microsoft YaHei", sans-serif`
      last = -1
    }

    const speed = (width: number) => (w + width) / scrollMs
    const xOf = (a: Active, t: number) => w - (t - a.start) * speed(a.width)

    // A lane takes a new comment once the last one is fully on screen and the
    // new one, if faster, will not catch it before it leaves.
    const laneFree = (prev: Active, width: number, t: number) => {
      if (xOf(prev, t) + prev.width + LANE_GAP > w) return false
      return t + (scrollMs * w) / (w + width) >= prev.start + scrollMs
    }

    const spawn = (c: DanmakuComment) => {
      const { modes, antiOverlap } = optionsRef.current
      if (!modes.includes(panelMode(c.mode))) return
      const t = c.time_ms
      ctx.font = fontSpec
      const width = ctx.measureText(c.text).width
      if (c.mode === 4) {
        for (let i = 0; i < bottomRows; i++) {
          if ((bottomLanes[i] ?? -Infinity) <= t) {
            bottomLanes[i] = t + FIXED_MS
            active.push({ c, start: t, width, lane: i })
            return
          }
        }
        return
      }
      if (c.mode === 5) {
        // A row whose scrolling comments have all passed the middle; new ones wait
        // until the top comment is gone.
        for (let i = 0; i < lanes; i++) {
          const prev = scrollLanes[i]
          if ((topLanes[i] ?? -Infinity) > t) continue
          if (prev && xOf(prev, t) + prev.width > (w - width) / 2) continue
          topLanes[i] = t + FIXED_MS
          active.push({ c, start: t, width, lane: i })
          return
        }
        return
      }
      const place = (lane: number) => {
        const a = { c, start: t, width, lane }
        scrollLanes[lane] = a
        active.push(a)
      }
      for (let i = 0; i < lanes; i++) {
        const prev = scrollLanes[i]
        if ((topLanes[i] ?? -Infinity) > t) continue
        if (prev && !laneFree(prev, width, t)) continue
        place(i)
        return
      }
      // All rows are taken: drop it, or let it run over another one.
      if (!antiOverlap) place(Math.floor(t) % lanes)
    }

    const emit = (from: number, to: number) => {
      for (let ws = Math.floor(from / WINDOW_MS) * WINDOW_MS; ws <= to; ws += WINDOW_MS) {
        const list = windows.get(ws)
        if (!list) continue
        for (let i = firstAfter(list, from); i < list.length && list[i].time_ms <= to; i++) {
          spawn(list[i])
        }
      }
    }

    const draw = (t: number) => {
      ctx.setTransform(dpr, 0, 0, dpr, 0, 0)
      ctx.clearRect(0, 0, w, h)
      active = active.filter((a) => {
        const life = a.c.mode === 4 || a.c.mode === 5 ? FIXED_MS : scrollMs
        return t >= a.start && t - a.start <= life && a.lane < (a.c.mode === 4 ? bottomRows : lanes)
      })
      if (active.length === 0) return
      ctx.font = fontSpec
      ctx.textBaseline = 'top'
      ctx.lineJoin = 'round'
      ctx.lineWidth = Math.max(2, font / 9)
      ctx.globalAlpha = optionsRef.current.opacity
      for (const a of active) {
        let x: number
        let y: number
        if (a.c.mode === 5) {
          x = (w - a.width) / 2
          y = top + a.lane * laneH
        } else if (a.c.mode === 4) {
          x = (w - a.width) / 2
          y = h - BOTTOM_MARGIN - (a.lane + 1) * laneH
        } else {
          x = xOf(a, t)
          y = top + a.lane * laneH
        }
        ctx.strokeStyle = isDark(a.c.color) ? 'rgba(255,255,255,0.75)' : 'rgba(0,0,0,0.7)'
        ctx.strokeText(a.c.text, x, y)
        ctx.fillStyle = `#${a.c.color.toString(16).padStart(6, '0')}`
        ctx.fillText(a.c.text, x, y)
      }
    }

    let raf = 0
    const frame = () => {
      raf = requestAnimationFrame(frame)
      const t = video.currentTime * 1000
      if (!Number.isFinite(t)) return
      const ws = Math.floor(t / WINDOW_MS) * WINDOW_MS
      load(ws)
      if (t - ws > WINDOW_MS - PREFETCH_MS) load(ws + WINDOW_MS)
      if (last < 0 || t < last || t - last > 1500) {
        // A seek or another layout: put back what should be on screen by now.
        active = []
        scrollLanes = []
        topLanes = []
        bottomLanes = []
        last = t - Math.max(scrollMs, FIXED_MS)
      }
      emit(last, t)
      last = t
      draw(t)
    }

    resize()
    const observer = new ResizeObserver(resize)
    observer.observe(video)
    video.addEventListener('resize', resize)
    video.addEventListener('ratechange', resize)
    layoutRef.current = resize
    raf = requestAnimationFrame(frame)

    return () => {
      cancelled = true
      cancelAnimationFrame(raf)
      observer.disconnect()
      video.removeEventListener('resize', resize)
      video.removeEventListener('ratechange', resize)
      layoutRef.current = null
      timers.forEach((id) => window.clearTimeout(id))
      ctx.setTransform(1, 0, 0, 1, 0, 0)
      ctx.clearRect(0, 0, canvas.width, canvas.height)
    }
  }, [visible, mediaFileId, video])

  return <canvas ref={canvasRef} className="absolute" aria-hidden="true" />
}
