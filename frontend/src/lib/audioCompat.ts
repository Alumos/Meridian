import type { MediaStreamRecord } from './api'

// Probe codec name -> MIME the browser can be asked about. A missing entry means
// "unknown": no up-front verdict, the runtime check still applies.
const AUDIO_MIME: Record<string, string> = {
  aac: 'audio/mp4; codecs="mp4a.40.2"',
  mp3: 'audio/mpeg',
  opus: 'audio/webm; codecs="opus"',
  vorbis: 'audio/webm; codecs="vorbis"',
  flac: 'audio/flac',
  ac3: 'audio/mp4; codecs="ac-3"',
  eac3: 'audio/mp4; codecs="ec-3"',
  dts: 'audio/mp4; codecs="dtsc"',
  truehd: 'audio/mp4; codecs="mlpa"',
  mlp: 'audio/mp4; codecs="mlpa"',
}

function channelLabel(channels: number | null) {
  if (!channels) return ''
  if (channels === 8) return '7.1'
  if (channels === 6) return '5.1'
  if (channels === 2) return '2.0'
  if (channels === 1) return '1.0'
  return `${channels}ch`
}

function codecLabel(stream: MediaStreamRecord) {
  const codec = stream.codec_name.toLowerCase()
  const profile = stream.codec_profile ?? ''
  const atmos = /atmos/i.test(profile) ? ' Atmos' : ''
  if (codec === 'truehd' || codec === 'mlp') return `TrueHD${atmos}`
  if (codec === 'dts') return /^dts/i.test(profile) ? profile : 'DTS'
  if (codec === 'eac3') return `E-AC3${atmos}`
  if (codec === 'ac3') return 'AC3'
  return codec.toUpperCase()
}

export function audioTrackLabel(stream: MediaStreamRecord) {
  return [codecLabel(stream), channelLabel(stream.channels)].filter(Boolean).join(' ')
}

function qualityTier(stream: MediaStreamRecord) {
  const codec = stream.codec_name.toLowerCase()
  const profile = (stream.codec_profile ?? '').toLowerCase()
  const atmos = profile.includes('atmos') ? 5 : 0
  if (codec === 'truehd' || codec === 'mlp') return 100 + atmos
  if (codec === 'dts') {
    if (/\bma\b|dts:x|dts-x/.test(profile)) return 90
    if (/hd|hra/.test(profile)) return 80
    return 60
  }
  if (codec === 'flac' || codec === 'alac' || codec.startsWith('pcm_')) return 85
  if (codec === 'eac3') return 70 + atmos
  if (codec === 'ac3') return 55
  if (codec === 'opus') return 50
  if (codec === 'aac') return 45
  if (codec === 'vorbis') return 40
  if (codec === 'mp3') return 30
  return 0
}

/** `true` / `false` from the browser's own `canPlayType`; `null` for codecs it can't be asked about. */
function browserDecodes(stream: MediaStreamRecord, probe: HTMLAudioElement | null): boolean | null {
  const codec = stream.codec_name.toLowerCase()
  const mime = codec.startsWith('pcm_') ? 'audio/wav' : AUDIO_MIME[codec]
  if (!mime || !probe) return null
  return probe.canPlayType(mime) !== ''
}

export interface AudioPlan {
  /** Audio streams in container order (the order of `video.audioTracks`). */
  tracks: MediaStreamRecord[]
  /** The track the file marks as default (else the first one). */
  intended: MediaStreamRecord | null
  /** Best-quality track this browser can decode: same language as `intended` first, then quality. */
  best: MediaStreamRecord | null
  /**
   * What a browser without `audioTracks` plays: Chromium skips undecodable tracks and plays the
   * first decodable one in container order, ignoring the default flag.
   */
  automatic: MediaStreamRecord | null
  /** Set when every audio track is known to be undecodable here. */
  undecodableLabel: string | null
}

export function planAudio(streams: MediaStreamRecord[]): AudioPlan {
  const tracks = streams
    .filter((s) => s.stream_type === 'audio')
    .sort((a, b) => a.stream_index - b.stream_index)
  const intended = tracks.find((s) => s.is_default) ?? tracks[0] ?? null
  const probe = typeof document === 'undefined' ? null : document.createElement('audio')
  const decodes = new Map(tracks.map((s) => [s.id, browserDecodes(s, probe)]))

  const lang = intended?.language ?? null
  const ranked = [...tracks].sort(
    (a, b) =>
      Number(b.language === lang) - Number(a.language === lang) ||
      qualityTier(b) - qualityTier(a) ||
      (b.channels ?? 0) - (a.channels ?? 0) ||
      Number(b.is_default) - Number(a.is_default) ||
      a.stream_index - b.stream_index,
  )
  const best = ranked.find((s) => decodes.get(s.id) === true) ?? null
  const automatic = tracks.find((s) => decodes.get(s.id) !== false) ?? null
  const noneDecodes = tracks.length > 0 && tracks.every((s) => decodes.get(s.id) === false)
  const top = ranked[0]
  const undecodableLabel =
    noneDecodes && top
      ? tracks.length > 1
        ? `${audioTrackLabel(top)} 等 ${tracks.length} 条`
        : audioTrackLabel(top)
      : null
  return { tracks, intended, best, automatic, undecodableLabel }
}

type AudioTrackLike = { enabled: boolean }
type AudioTrackListLike = { length: number; [index: number]: AudioTrackLike }

/**
 * Enables `track` through `HTMLMediaElement.audioTracks` where the browser exposes it
 * (Safari; Chrome / Firefox only behind flags). Returns false when it can't switch.
 */
export function selectAudioTrack(video: HTMLVideoElement, plan: AudioPlan, track: MediaStreamRecord) {
  const list = (video as HTMLVideoElement & { audioTracks?: AudioTrackListLike }).audioTracks
  const index = plan.tracks.indexOf(track)
  if (!list || list.length !== plan.tracks.length || index < 0) return false
  for (let i = 0; i < list.length; i += 1) list[i].enabled = i === index
  return true
}

type AudioCounters = HTMLVideoElement & {
  webkitAudioDecodedByteCount?: number
  mozHasAudio?: boolean
}

/** `false` once the element has played but decoded no audio; `null` when the browser can't tell. */
export function videoHasDecodedAudio(video: HTMLVideoElement): boolean | null {
  const v = video as AudioCounters
  if (typeof v.webkitAudioDecodedByteCount === 'number') return v.webkitAudioDecodedByteCount > 0
  if (typeof v.mozHasAudio === 'boolean') return v.mozHasAudio
  return null
}
