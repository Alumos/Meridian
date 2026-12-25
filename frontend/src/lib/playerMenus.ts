import type { Setting } from 'artplayer'
import type { MediaStreamRecord, PlaybackSubtitle, TranscodeOffer } from './api'
import type { Artplayer } from './artPlayer'
import { audioTrackLabel } from './audioCompat'
import type { QualityChoice } from './playbackPlan'

const FRAME_RATES = [60, 30, 24]
const WIDE = 320

interface Choice<T> {
  label: string
  value: T
}

// ArtPlayer takes labels as HTML, and some of ours come from file names.
function escape(text: string) {
  const holder = document.createElement('span')
  holder.textContent = text
  return holder.innerHTML
}

function heightLabel(height: number) {
  return height === 2160 ? '4K' : `${height}p`
}

function put(art: Artplayer, name: string, setting: Setting | null) {
  if (setting) art.setting.update({ ...setting, name })
  else if (art.setting.find(name)) art.setting.remove(name)
}

/** A row of the settings panel that opens a list; none when there is nothing to choose. */
function list<T>(title: string, choices: Choice<T>[], current: T, onSelect: (value: T) => void, width?: number) {
  if (choices.length < 2) return null
  return {
    html: title,
    width,
    tooltip: escape(choices.find((choice) => choice.value === current)?.label ?? ''),
    selector: choices.map(({ label, value }) => ({ html: escape(label), default: value === current, choice: value })),
    onSelect: (item) => {
      onSelect(item.choice as T)
      return item.html
    },
  } satisfies Setting
}

export interface QualityMenu {
  offer: TranscodeOffer
  video: MediaStreamRecord | null
  choice: QualityChoice
  onChoice: (choice: QualityChoice) => void
}

/** Picture size in the control bar; bitrate and frame rate, once a size is fixed, in the settings. */
export function syncQuality(art: Artplayer, menu: QualityMenu | null) {
  if (!menu) {
    if (art.controls.quality) art.controls.remove('quality')
    put(art, 'bitrate', null)
    put(art, 'fps', null)
    return
  }
  const { offer, video, choice, onChoice } = menu
  // A 3840x1600 film counts as 4K.
  const sourceHeight = Math.max(video?.height ?? 0, ((video?.width ?? 0) * 9) / 16) || 2160
  const tiers = offer.tiers.filter((tier) => tier.height <= sourceHeight * 1.1)
  const tier = tiers.find((t) => t.height === choice.height)
  const rates = FRAME_RATES.filter((fps) => (video?.frame_rate ?? 0) > fps + 0.5)

  const sizes: Choice<QualityChoice['height']>[] = [
    ...tiers.map((t) => ({ label: heightLabel(t.height), value: t.height })),
    { label: '原始', value: 'original' },
    { label: '自动', value: 'auto' },
  ]
  const label = sizes.find((size) => size.value === choice.height)?.label ?? '自动'
  art.controls.update({
    name: 'quality',
    position: 'right',
    index: 5,
    html: label,
    selector: sizes.map(({ label: html, value }) => ({ html, default: value === choice.height, choice: value })),
    onSelect: (item) => {
      const height = (item as unknown as { choice: QualityChoice['height'] }).choice
      onChoice({ height, kbps: null, fps: typeof height === 'number' ? choice.fps : null })
      // What plays now; a new choice may still have to be confirmed.
      return label
    },
  })

  put(
    art,
    'bitrate',
    tier
      ? list(
          '码率',
          tier.kbps.map((kbps) => ({ label: `${kbps / 1000} Mbps`, value: kbps })),
          choice.kbps ?? tier.kbps[1],
          (kbps) => onChoice({ ...choice, kbps }),
        )
      : null,
  )
  put(
    art,
    'fps',
    tier
      ? list(
          '帧率',
          [{ label: '原始', value: null as number | null }, ...rates.map((fps) => ({ label: `${fps} 帧`, value: fps }))],
          choice.fps !== null && rates.includes(choice.fps) ? choice.fps : null,
          (fps) => onChoice({ ...choice, fps }),
        )
      : null,
  )
}

export function syncAudio(
  art: Artplayer,
  tracks: MediaStreamRecord[],
  current: number | null,
  onSelect: (streamIndex: number) => void,
) {
  const choices = tracks.map((track) => ({
    label: [track.language, track.title, audioTrackLabel(track)].filter(Boolean).join(' · '),
    value: track.stream_index as number | null,
  }))
  put(art, 'audio', list('音轨', choices, current, (index) => index !== null && onSelect(index), WIDE))
}

const subtitleButton = (active: boolean) => (active ? '字幕' : '<span class="mrd-control-muted">字幕</span>')

export function syncSubtitles(
  art: Artplayer,
  subtitles: PlaybackSubtitle[],
  current: string | null,
  onSelect: (id: string | null) => void,
) {
  put(art, 'subtitle', null)
  if (subtitles.length === 0) {
    if (art.controls.subtitle) art.controls.remove('subtitle')
    return
  }
  const choices: Choice<string | null>[] = [
    { label: '关闭', value: null },
    ...subtitles.map(({ id, label }) => ({ label, value: id })),
  ]
  art.controls.update({
    name: 'subtitle',
    position: 'right',
    index: 10,
    html: subtitleButton(current !== null),
    selector: choices.map(({ label, value }) => ({ html: escape(label), default: value === current, choice: value })),
    onSelect: (item) => {
      const next = (item as unknown as { choice: string | null }).choice
      onSelect(next)
      return subtitleButton(next !== null)
    },
  })
}

/** Slider for subtitles that are out of step, or none. */
export function syncSubtitleDelay(art: Artplayer, onDelay: ((seconds: number) => void) | null) {
  const label = (seconds: number) => `${seconds} 秒`
  put(
    art,
    'subtitle-delay',
    onDelay && {
      html: '字幕延迟',
      tooltip: label(0),
      range: [0, -10, 10, 0.5],
      onChange: (item) => label(item.range?.[0] ?? 0),
      onRange: (item) => {
        const seconds = item.range?.[0] ?? 0
        onDelay(seconds)
        return label(seconds)
      },
    },
  )
}
