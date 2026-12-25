import type { Mode, Option } from 'artplayer-plugin-danmuku'

/** What the player's danmaku panel can change. */
export type DanmakuOptions = Required<
  Pick<
    Option,
    'visible' | 'opacity' | 'margin' | 'fontSize' | 'speed' | 'modes' | 'antiOverlap' | 'synchronousPlayback'
  >
>

const KEY = 'meridian.cinema.danmaku'

const DEFAULTS: DanmakuOptions = {
  visible: true,
  opacity: 0.9,
  margin: [10, '25%'],
  fontSize: '4%',
  speed: 7.5,
  modes: [0, 1, 2],
  antiOverlap: true,
  synchronousPlayback: false,
}

export function pickDanmakuOptions(option: Option): DanmakuOptions {
  const keys = Object.keys(DEFAULTS) as (keyof DanmakuOptions)[]
  return Object.fromEntries(keys.map((key) => [key, option[key] ?? DEFAULTS[key]])) as unknown as DanmakuOptions
}

export function readDanmakuOptions(): DanmakuOptions {
  try {
    const stored = window.localStorage.getItem(KEY)
    if (stored === 'off') return { ...DEFAULTS, visible: false }
    return pickDanmakuOptions(JSON.parse(stored ?? '{}') as Option)
  } catch {
    // Private mode or an unreadable value.
    return DEFAULTS
  }
}

export function saveDanmakuOptions(options: DanmakuOptions) {
  try {
    window.localStorage.setItem(KEY, JSON.stringify(options))
  } catch {
    // Private mode: keep the choice for this session only.
  }
}

/** Our sources number the modes like Bilibili: 4 is bottom, 5 is top, the others scroll. */
export function panelMode(mode: number): Mode {
  return mode === 5 ? 1 : mode === 4 ? 2 : 0
}

/** `12` or `'25%'` in pixels. */
export function toPixels(value: number | string, whole: number) {
  return typeof value === 'number' ? value : (whole * Number.parseFloat(value)) / 100
}
