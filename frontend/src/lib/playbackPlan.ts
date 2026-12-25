import type { MediaStreamRecord, PlaybackSessionResponse, TranscodeRequest } from './api'
import type { AudioPlan } from './audioCompat'

export interface QualityChoice {
  /**
   * `auto` plays directly where the browser can and converts otherwise; `original` keeps the
   * picture as it is and converts at most the sound.
   */
  height: 'auto' | 'original' | number
  kbps: number | null
  fps: number | null
}

const CHOICE_KEY = 'meridian.cinema.quality'
export const AUTO_QUALITY: QualityChoice = { height: 'auto', kbps: null, fps: null }

export function readQualityChoice(): QualityChoice {
  try {
    const stored = JSON.parse(window.localStorage.getItem(CHOICE_KEY) ?? 'null') as QualityChoice | null
    if (stored && (typeof stored.height === 'number' || stored.height === 'original')) return stored
  } catch {
    // Private mode or an unreadable value.
  }
  return AUTO_QUALITY
}

export function saveQualityChoice(choice: QualityChoice) {
  try {
    window.localStorage.setItem(CHOICE_KEY, JSON.stringify(choice))
  } catch {
    // Private mode: keep the choice for this session only.
  }
}

const VIDEO_MIME: Record<string, string> = {
  h264: 'video/mp4; codecs="avc1.640033"',
  hevc: 'video/mp4; codecs="hvc1.2.4.L153.B0"',
  av1: 'video/mp4; codecs="av01.0.12M.10"',
  vp8: 'video/webm; codecs="vp8"',
  vp9: 'video/webm; codecs="vp9"',
}
const WEB_CONTAINERS = ['mp4', 'm4v', 'mov', 'webm', 'mkv']

export function mainVideo(streams: MediaStreamRecord[]) {
  return streams.find((s) => s.stream_type === 'video' && (s.width ?? 0) > 0) ?? null
}

function canPlay(mime: string | undefined) {
  return !!mime && document.createElement('video').canPlayType(mime) !== ''
}

function isSafari() {
  return /^((?!chrome|chromium|android|crios|fxios).)*safari/i.test(navigator.userAgent)
}

function isHdr(video: MediaStreamRecord | null) {
  return !!video?.dynamic_range && video.dynamic_range !== 'SDR'
}

/** HDR the screen cannot show: let the server's GPU map it rather than rely on the browser. */
function needsToneMapping(session: PlaybackSessionResponse, video: MediaStreamRecord | null) {
  return (
    isHdr(video) &&
    session.transcode?.hardware === true &&
    !window.matchMedia('(dynamic-range: high)').matches
  )
}

/** The drive plays its own converted version: a web MP4, whose tracks may differ from the original's. */
export function playsDriveVersion(session: PlaybackSessionResponse, choice: QualityChoice) {
  return session.delivery_mode === 'drive_302' && choice.height === 'auto'
}

/** Address of the file for the browser to play as it is. */
export function directUrl(session: PlaybackSessionResponse, choice: QualityChoice) {
  return session.delivery_mode === 'drive_302' && !playsDriveVersion(session, choice)
    ? `${session.play_url}?original=true`
    : session.play_url
}

/** Whether the browser is known to fail (or show wrong colors) when it plays the file as it is. */
export function needsConversion(session: PlaybackSessionResponse, audio: AudioPlan) {
  const extension = session.file_name.split('.').pop()?.toLowerCase() ?? ''
  if (!WEB_CONTAINERS.includes(extension) || (extension === 'mkv' && isSafari())) return true
  if (audio.undecodableLabel !== null) return true
  const video = mainVideo(session.streams)
  if (!video) return false
  const codec = video.codec_name.toLowerCase()
  if (!canPlay(VIDEO_MIME[codec])) return true
  if (codec === 'h264' && (video.bit_depth ?? 8) > 8) return true
  if (video.dv_profile === 5 && !canPlay('video/mp4; codecs="dvh1.05.06"')) return true
  return needsToneMapping(session, video)
}

/** Video codecs the server may leave untouched, so that only the sound is converted. */
function copyCodecs(session: PlaybackSessionResponse, choice: QualityChoice) {
  if (choice.height === 'auto' && needsToneMapping(session, mainVideo(session.streams))) return []
  const mse = typeof MediaSource === 'undefined' ? null : MediaSource
  return ['h264', 'hevc'].filter((codec) => mse?.isTypeSupported(VIDEO_MIME[codec]) ?? codec === 'h264')
}

export function transcodeRequest(
  session: PlaybackSessionResponse,
  choice: QualityChoice,
  audioStreamIndex: number | null,
  startSeconds: number,
  keepVideo: boolean,
  confirmed: boolean,
  near: boolean,
): TranscodeRequest {
  const fixed = typeof choice.height === 'number'
  return {
    start_ms: Math.round(startSeconds * 1000),
    height: fixed ? (choice.height as number) : null,
    video_kbps: fixed ? choice.kbps : null,
    max_fps: fixed ? choice.fps : null,
    audio_stream_index: audioStreamIndex,
    copy_codecs: !fixed && keepVideo ? copyCodecs(session, choice) : [],
    confirmed,
    near,
  }
}
