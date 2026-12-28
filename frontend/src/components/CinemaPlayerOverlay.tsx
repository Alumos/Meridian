import { useCallback, useEffect, useEffectEvent, useRef, useState } from 'react'
import { createPortal } from 'react-dom'
import { useMutation } from '@tanstack/react-query'
import { AnimatePresence, motion } from 'motion/react'
import { CheckIcon, CopyIcon, InfoIcon, SkipForwardIcon, XIcon } from './Icons'
import { DanmakuLayer } from './DanmakuLayer'
import { ConfirmDialog } from './Dialog'
import { MediaBadgeStrip } from './MediaBadges'
import {
  ApiClientError,
  closeTranscode,
  createPlaybackSession,
  createTranscode,
  formatBytes,
  formatPlaybackClock,
  reportPlaybackProgress,
  type DanmakuStatus,
  type MediaStreamRecord,
  type PlaybackSessionResponse,
  type TranscodeSession,
} from '../lib/api'
import { absoluteUrl } from '../lib/format'
import { useCopiedFlag } from '../lib/hooks'
import { loadArtPlayer, type Artplayer } from '../lib/artPlayer'
import {
  audioTrackLabel,
  planAudio,
  selectAudioTrack,
  videoHasDecodedAudio,
  type AudioPlan,
} from '../lib/audioCompat'
import { pickDanmakuOptions, readDanmakuOptions, saveDanmakuOptions } from '../lib/danmakuOptions'
import { attachHls } from '../lib/hlsPlayer'
import { isNear, roundTrip } from '../lib/nearby'
import {
  AUTO_QUALITY,
  directUrl,
  mainVideo,
  needsConversion,
  playsDriveVersion,
  readQualityChoice,
  saveQualityChoice,
  transcodeRequest,
  type QualityChoice,
} from '../lib/playbackPlan'
import { syncAudio, syncQuality, syncSubtitleDelay, syncSubtitles } from '../lib/playerMenus'
import { showSubtitle } from '../lib/subtitleTrack'

/** What the `<video>` element plays: the file itself, or a conversion made by the server. */
type PlayerSource = { kind: 'direct'; url: string } | { kind: 'converted'; stream: TranscodeSession; start: number }

const NEXT_ICON =
  '<svg width="22" height="22" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"><path d="M5 5.5l9 6.5-9 6.5z" fill="currentColor" stroke="none"/><path d="M18 5.5v13"/></svg>'

/** Settings to restart the film with. */
interface Replay {
  quality?: QualityChoice
  audio?: number
  force?: boolean
  keepVideo?: boolean
}

/** Where playback begins, in seconds, for a fresh session. */
function resumeSeconds(session: PlaybackSessionResponse) {
  const position = session.resume_position_ms
  if (position < 5000 || session.is_played) return 0
  const tooLate = session.duration_ms !== null && position >= session.duration_ms - 15_000
  return tooLate ? 0 : position / 1000
}

export interface ActivePlaybackTarget {
  fileId: string
  title: string
  subtitle?: string
  /** Plays the next episode, if there is one. */
  onNext?: () => void
}

/** Holds the player for as long as the cinema is open, so fullscreen lasts across episodes. */
function ArtStage({ onArt, onFail }: { onArt: (art: Artplayer | null) => void; onFail: () => void }) {
  const ref = useRef<HTMLDivElement | null>(null)
  const fail = useEffectEvent(onFail)

  useEffect(() => {
    let art: Artplayer | null = null
    let gone = false
    loadArtPlayer()
      .then((create) => {
        if (gone || !ref.current) return
        art = create(ref.current)
        onArt(art)
      })
      .catch(() => {
        if (!gone) fail()
      })
    return () => {
      gone = true
      onArt(null)
      art?.destroy()
    }
  }, [onArt])

  return <div ref={ref} className="absolute inset-0" />
}

export function CinemaPlayerOverlay({
  target,
  onClose,
  onProgressSynced,
}: {
  target: ActivePlaybackTarget | null
  onClose: () => void
  onProgressSynced?: () => void
}) {
  const [art, setArt] = useState<Artplayer | null>(null)
  const retriedRef = useRef(false)
  const lastSyncRef = useRef<number>(0)
  const audioCheckRef = useRef<{ playingSince: number | null; done: boolean }>({
    playingSince: null,
    done: false,
  })

  const [session, setSession] = useState<PlaybackSessionResponse | null>(null)
  const [errorMsg, setErrorMsg] = useState<string | null>(null)
  const [codecError, setCodecError] = useState<string | null>(null)
  const [audioIssue, setAudioIssue] = useState<string | null>(null)
  const [audioPlan, setAudioPlan] = useState<AudioPlan | null>(null)
  const [playingTrack, setPlayingTrack] = useState<MediaStreamRecord | null>(null)
  const [showCompatTip, setShowCompatTip] = useState(false)
  const { isCopied, copy } = useCopiedFlag()
  const [resumedFromMs, setResumedFromMs] = useState<number | null>(null)
  const [skipPrompt, setSkipPrompt] = useState<'intro' | 'credits' | null>(null)
  const [danmaku, setDanmaku] = useState(readDanmakuOptions)
  const [danmakuStatus, setDanmakuStatus] = useState<DanmakuStatus | null>(null)
  const [source, setSource] = useState<PlayerSource | null>(null)
  const [quality, setQuality] = useState(readQualityChoice)
  const [audioChoice, setAudioChoice] = useState<number | null>(null)
  const [subtitleId, setSubtitleId] = useState<string | null>(null)
  // Position to go to once the next source has loaded.
  const startAtRef = useRef(0)
  const recreatedRef = useRef(0)
  // Outside the home network, what the viewer wants converted waits for their consent, which lasts
  // until the player closes.
  const [asking, setAsking] = useState<Replay | null>(null)
  const agreedRef = useRef(false)
  const nearRef = useRef(false)

  const askAgain = (detail: string) => {
    setCodecError(detail)
    agreedRef.current = false
    nearRef.current = false
    setSession((s) => (s?.transcode ? { ...s, transcode: { ...s.transcode, confirm: true } } : s))
    setAsking({ force: true })
  }

  const convertMutation = useMutation({
    mutationFn: async (args: {
      session: PlaybackSessionResponse
      quality: QualityChoice
      audio: number | null
      start: number
      keepVideo: boolean
    }) => ({
      start: args.start,
      stream: await createTranscode(
        args.session.media_file_id,
        transcodeRequest(
          args.session,
          args.quality,
          args.audio,
          args.start,
          args.keepVideo,
          agreedRef.current || nearRef.current,
          nearRef.current,
        ),
      ),
    }),
    onSuccess: ({ stream, start }) => setSource({ kind: 'converted', stream, start }),
    onError: (err) => {
      if (err instanceof ApiClientError && err.code === 'TRANSCODE_CONFIRM') askAgain(err.message)
      else setCodecError(err instanceof Error ? err.message : '服务器无法转码这部影片')
    },
  })

  const wantsConversion = (
    data: PlaybackSessionResponse,
    plan: AudioPlan,
    next: { quality: QualityChoice; audio: number | null; force?: boolean },
  ) => {
    if (data.transcode === null) return false
    if (!next.force && playsDriveVersion(data, next.quality)) {
      return next.audio !== null && next.audio !== plan.intended?.stream_index
    }
    return (
      next.force ||
      (next.audio !== null && next.audio !== plan.automatic?.stream_index) ||
      typeof next.quality.height === 'number' ||
      (next.quality.height === 'original' && plan.undecodableLabel !== null) ||
      (next.quality.height === 'auto' && needsConversion(data, plan))
    )
  }

  /** Chooses the source for the current settings and starts it at `start` seconds. */
  const play = (
    data: PlaybackSessionResponse,
    plan: AudioPlan,
    start: number,
    next: { quality: QualityChoice; audio: number | null; force?: boolean; keepVideo?: boolean },
  ) => {
    startAtRef.current = start
    setCodecError(null)
    const convert = wantsConversion(data, plan, next)
    if (!convert || data.transcode?.confirm) {
      const driveVersion = playsDriveVersion(data, next.quality)
      const undecodable = driveVersion ? null : plan.undecodableLabel
      const url = directUrl(data, next.quality)
      setAudioIssue(undecodable)
      setPlayingTrack(driveVersion ? plan.intended : plan.automatic)
      audioCheckRef.current = { playingSince: null, done: undecodable !== null }
      setSource((s) => (s?.kind === 'direct' && s.url === url ? s : { kind: 'direct', url }))
      if (convert && undecodable === null) setCodecError('浏览器可能放不了这部影片，转码后可以播放。')
      return
    }
    const audio = next.audio ?? plan.intended?.stream_index ?? null
    setAudioIssue(null)
    setPlayingTrack(plan.tracks.find((t) => t.stream_index === audio) ?? null)
    audioCheckRef.current = { playingSince: null, done: true }
    setSource(null)
    convertMutation.mutate({
      session: data,
      quality: next.quality,
      audio,
      start,
      keepVideo: next.keepVideo ?? true,
    })
  }

  /** Restarts the film where it is, with other settings. */
  const replay = (next: Replay, data = session) => {
    if (!data || !audioPlan) return
    const wanted = {
      quality: next.quality ?? quality,
      audio: next.audio ?? audioChoice,
      force: next.force,
      keepVideo: next.keepVideo,
    }
    if (data.transcode?.confirm && wantsConversion(data, audioPlan, wanted)) {
      setAsking(next)
      return
    }
    if (next.quality) {
      setQuality(next.quality)
      // What suits the road does not have to suit the sofa.
      if (!data.transcode?.confirm && !agreedRef.current) saveQualityChoice(next.quality)
    }
    if (next.audio !== undefined) setAudioChoice(next.audio)
    const position = art?.video.currentTime || startAtRef.current
    play(data, audioPlan, position, wanted)
  }

  const agree = () => {
    if (!session?.transcode || !asking) return
    agreedRef.current = true
    const data = { ...session, transcode: { ...session.transcode, confirm: false } }
    setSession(data)
    setAsking(null)
    replay(asking, data)
  }

  /** The server may convert without asking the viewer first. */
  const mayConvert = session?.transcode?.confirm === false

  const sessionMutation = useMutation({
    mutationFn: async (fileId: string) => {
      nearRef.current = false
      const data = await createPlaybackSession(fileId)
      if (!data.transcode?.confirm) return data
      nearRef.current = isNear(await roundTrip())
      const confirm = !agreedRef.current && !nearRef.current
      return { ...data, transcode: { ...data.transcode, confirm } }
    },
    onSuccess: (data) => {
      setSession(data)
      setErrorMsg(null)
      setCodecError(null)
      const plan = planAudio(data.streams)
      setAudioPlan(plan)
      setShowCompatTip(false)
      const start = resumeSeconds(data)
      setResumedFromMs(start > 0 ? start * 1000 : null)
      setAudioChoice(null)
      recreatedRef.current = 0
      const choice = data.transcode?.confirm ? AUTO_QUALITY : quality
      setQuality(choice)
      play(data, plan, start, { quality: choice, audio: null })
      setSubtitleId(data.subtitles.find((sub) => sub.is_default)?.id ?? null)
      setSkipPrompt(null)
      setDanmakuStatus(null)
      lastSyncRef.current = 0
    },
    onError: (err) => {
      setSession(null)
      setErrorMsg(err instanceof Error ? err.message : '无法建立 302 播放会话')
    },
  })

  useEffect(() => {
    setSource(null)
    if (!target) {
      setSession(null)
      setErrorMsg(null)
      setCodecError(null)
      setAudioIssue(null)
      setAsking(null)
      agreedRef.current = false
      return
    }
    sessionMutation.mutate(target.fileId)
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [target?.fileId])

  const flushProgress = useCallback(
    (force = false, markFinished = false, stopped = false) => {
      const video = art?.video
      if (!session || !video) return
      if (!Number.isFinite(video.currentTime)) return

      const now = Date.now()
      if (!force && now - lastSyncRef.current < 9000) return
      lastSyncRef.current = now

      const positionMs = Math.max(0, Math.round(video.currentTime * 1000))
      const durationMs =
        Number.isFinite(video.duration) && video.duration > 0
          ? Math.round(video.duration * 1000)
          : (session.duration_ms ?? 0)

      if (positionMs < 1000 && !markFinished) return

      void reportPlaybackProgress({
        media_file_id: session.media_file_id,
        position_ms: positionMs,
        duration_ms: durationMs,
        is_played: markFinished ? true : undefined,
        stopped: stopped || undefined,
        paused: video.paused || undefined,
      })
        .then(() => {
          onProgressSynced?.()
        })
        .catch(() => {
          // Best-effort heartbeat; avoid interrupting playback UI.
        })
    },
    [art, onProgressSynced, session],
  )

  const handleClose = useCallback(() => {
    flushProgress(true, false, true)
    onClose()
  }, [flushProgress, onClose])

  const playNext = (finished: boolean) => {
    flushProgress(true, finished, true)
    target?.onNext?.()
  }

  const onKeyDown = useEffectEvent((event: KeyboardEvent) => {
    if (asking || event.altKey || event.ctrlKey || event.metaKey) return
    if (event.key === 'Escape') {
      // Leaves one thing at a time; the browser itself leaves fullscreen.
      if (art?.setting.show) art.setting.show = false
      else if (!art?.fullscreen) handleClose()
      return
    }
    const focus = event.target instanceof HTMLElement ? event.target.tagName : ''
    // Sliders keep the arrows, buttons the space bar.
    const taken = focus === 'INPUT' ? event.code.startsWith('Arrow') : focus === 'BUTTON' && event.code === 'Space'
    if (!art?.isReady || taken) return
    const actions: Record<string, () => void> = {
      Space: () => art.toggle(),
      ArrowLeft: () => (art.backward = 5),
      ArrowRight: () => (art.forward = 5),
      ArrowUp: () => (art.volume += 0.1),
      ArrowDown: () => (art.volume -= 0.1),
      KeyF: () => (art.fullscreen = !art.fullscreen),
      KeyM: () => (art.muted = !art.muted),
      KeyD: () => art.query<HTMLElement>('.apd-toggle')?.click(),
    }
    const action = actions[event.code]
    if (!action) return
    event.preventDefault()
    action()
  })

  const open = target !== null
  useEffect(() => {
    if (!open) return
    const listener = (event: KeyboardEvent) => onKeyDown(event)
    window.addEventListener('keydown', listener)
    return () => window.removeEventListener('keydown', listener)
  }, [open])

  const absolutePlayUrl = session ? absoluteUrl(session.play_url) : ''

  const copyDirectUrl = async () => {
    if (!absolutePlayUrl) return
    await copy(absolutePlayUrl)
  }

  const updateSkipPrompt = () => {
    const video = art?.video
    const skip = session?.skip
    if (!video || !skip) return
    const nowMs = video.currentTime * 1000
    const durationMs = Number.isFinite(video.duration) ? video.duration * 1000 : null
    const creditsStart =
      skip.credits_start_ms ??
      (durationMs !== null && skip.credits_from_end_ms !== null
        ? durationMs - skip.credits_from_end_ms
        : null)
    let next: 'intro' | 'credits' | null = null
    if (
      skip.intro_start_ms !== null &&
      skip.intro_end_ms !== null &&
      nowMs >= skip.intro_start_ms &&
      nowMs < skip.intro_end_ms - 1000
    ) {
      next = 'intro'
    } else if (creditsStart !== null && nowMs >= creditsStart && target?.onNext) {
      next = 'credits'
    }
    setSkipPrompt((prev) => (prev === next ? prev : next))
  }

  // canPlayType can't see every case (unprobed files, platform decoders that fail):
  // after a few seconds of real playback, trust the element's own audio counters.
  const checkDecodedAudio = () => {
    const video = art?.video
    const check = audioCheckRef.current
    if (!video || !session || check.done || video.paused || check.playingSince === null) return
    if (performance.now() - check.playingSince < 4000) return
    check.done = true
    if (!playingTrack && !session.spec_tags.audio_codec) return
    if (videoHasDecodedAudio(video) === false) {
      if (mayConvert) {
        replay({ force: true })
        return
      }
      setAudioIssue(
        playingTrack
          ? audioTrackLabel(playingTrack)
          : (session.spec_tags.audio_codec ?? '').replace(/\./g, ' '),
      )
    }
  }

  const onLoadedMetadata = useEffectEvent(() => {
    const video = art?.video
    if (!video || !session) return
    if (audioPlan?.best && audioPlan.best !== playingTrack && selectAudioTrack(video, audioPlan, audioPlan.best)) {
      setPlayingTrack(audioPlan.best)
    }
    const start = startAtRef.current
    if (source?.kind === 'direct' && start > 0 && Math.abs(video.currentTime - start) > 1) {
      video.currentTime = start
    }
  })

  const onTimeUpdate = useEffectEvent(() => {
    flushProgress(false, false)
    updateSkipPrompt()
    checkDecodedAudio()
  })

  const onEnded = useEffectEvent(() => playNext(true))

  const onError = useEffectEvent(() => {
    const video = art?.video
    if (!video?.error || source?.kind !== 'direct') return
    if (!retriedRef.current && video.readyState === 0) {
      // Nothing loaded: 115 may still be closing the previous connection.
      retriedRef.current = true
      window.setTimeout(() => {
        if (video.getAttribute('src') !== source.url) return
        video.load()
        void video.play().catch(() => {})
      }, 2500)
      return
    }
    if (mayConvert && quality.height === 'auto') {
      // An unknown container may hold video that is fine; a decoder that broke is not.
      replay({ force: true, keepVideo: video.error.code !== MediaError.MEDIA_ERR_DECODE })
      return
    }
    const damaged = session?.probe_status === 'failed' && !/\.iso$/i.test(session.file_name)
    setCodecError(
      (damaged && '这个文件的媒体信息也读不出来，内容可能已损坏，建议更换来源。') ||
        session?.browser_compat_hint ||
        '当前浏览器原生播放器无法解码该视频格式或音轨。你可以切换 Safari、复制播放链接到 IINA / VLC，或用 Infuse / VidHub 原盘播放。',
    )
  })

  const onPause = useEffectEvent(() => flushProgress(true, false))

  // The listeners end with the player itself.
  useEffect(() => {
    if (!art) return
    const { video } = art
    art.on('video:loadedmetadata', () => onLoadedMetadata())
    art.on('video:timeupdate', () => onTimeUpdate())
    art.on('video:pause', () => onPause())
    art.on('video:ended', () => onEnded())
    art.on('video:error', () => onError())
    art.on('video:playing', () => {
      audioCheckRef.current.playingSince ??= performance.now()
    })
    art.on('video:ratechange', () => {
      // Loading another source goes back to the default speed.
      if (video.readyState > 0) video.defaultPlaybackRate = video.playbackRate
    })
    art.on('artplayerPluginDanmuku:config', (option) => {
      const next = pickDanmakuOptions(option as Parameters<typeof pickDanmakuOptions>[0])
      saveDanmakuOptions(next)
      setDanmaku(next)
    })
  }, [art])

  const onGone = useEffectEvent(() => {
    // Expired, or the server restarted: continue with a new conversion.
    if (recreatedRef.current >= 3) {
      setCodecError('转码中断了，请重新播放')
      return
    }
    recreatedRef.current += 1
    replay({ force: true })
  })

  const onConversionFail = useEffectEvent((stream: TranscodeSession, detail: string | null, code?: string) => {
    if (code === 'TRANSCODE_CONFIRM') askAgain(detail ?? '不在家里的局域网，转码前需要确认')
    // Copying the video may be what failed; convert it as well before giving up.
    else if (stream.mode === 'copy') replay({ force: true, keepVideo: false })
    else setCodecError(detail ?? '服务器转码失败，详情见应用日志')
  })

  useEffect(() => {
    if (!art || !source) return
    const { video } = art
    retriedRef.current = false
    if (source.kind === 'converted') {
      return attachHls(video, source.stream.playlist_url, source.start, {
        onGone: () => onGone(),
        onFail: (detail, code) => onConversionFail(source.stream, detail, code),
      })
    }
    video.src = source.url
    return () => {
      // 115 serves a file over two connections at most: hang up, so that the next one gets through.
      video.removeAttribute('src')
      video.load()
    }
  }, [art, source])

  // A spinner while there is nothing to play yet; after that the player knows best.
  const preparing = !source && !errorMsg && !codecError
  useEffect(() => {
    if (art && !source) art.loading.show = preparing
  }, [art, preparing, source])

  const onReplay = useEffectEvent((next: Replay) => replay(next))

  // Also after the question was answered: the menu has already marked what was clicked.
  useEffect(() => {
    if (!art || asking) return
    const offer = session?.transcode
    syncQuality(
      art,
      offer
        ? { offer, video: mainVideo(session.streams), choice: quality, onChoice: (next) => onReplay({ quality: next }) }
        : null,
    )
  }, [art, asking, quality, session])

  useEffect(() => {
    if (!art || asking) return
    const tracks = session?.transcode && audioPlan ? audioPlan.tracks : []
    syncAudio(art, tracks, playingTrack?.stream_index ?? null, (index) => onReplay({ audio: index }))
  }, [art, asking, audioPlan, playingTrack, session])

  useEffect(() => {
    if (art) syncSubtitles(art, session?.subtitles ?? [], subtitleId, setSubtitleId)
  }, [art, session, subtitleId])

  const subtitle = session?.subtitles.find((sub) => sub.id === subtitleId)
  useEffect(() => {
    if (!art || !subtitle) return
    const shown = showSubtitle(art.video, subtitle)
    syncSubtitleDelay(art, shown.setDelay)
    return () => {
      shown.remove()
      if (!art.isDestroy) syncSubtitleDelay(art, null)
    }
  }, [art, subtitle])

  const onNext = useEffectEvent(() => playNext(false))
  const hasNext = target?.onNext !== undefined
  useEffect(() => {
    if (!art || !hasNext) return
    art.controls.add({
      name: 'next',
      position: 'left',
      index: 15,
      tooltip: '下一集',
      html: NEXT_ICON,
      click: () => onNext(),
    })
    return () => {
      if (!art.isDestroy) art.controls.remove('next')
    }
  }, [art, hasNext])

  useEffect(() => {
    if (!resumedFromMs) return
    const timer = window.setTimeout(() => setResumedFromMs(null), 10_000)
    return () => window.clearTimeout(timer)
  }, [resumedFromMs])

  useEffect(() => {
    if (source?.kind !== 'converted') return
    const { session_id } = source.stream
    return () => closeTranscode(session_id)
  }, [source])

  useEffect(() => {
    if (source?.kind !== 'converted') return
    const { session_id } = source.stream
    const leave = () => closeTranscode(session_id)
    window.addEventListener('pagehide', leave)
    return () => window.removeEventListener('pagehide', leave)
  }, [source])

  const badge =
    source?.kind === 'converted'
      ? source.stream.mode === 'copy'
        ? '音频转码'
        : `转码 ${source.stream.width}×${source.stream.height}`
      : session?.delivery_mode === 'p115_302' || (session && playsDriveVersion(session, quality))
        ? '云端直连'
        : session?.delivery_mode === 'cloud_drive' || session?.delivery_mode === 'drive_302'
          ? '网盘播放'
          : '本地文件'

  const askedHeight = asking?.quality?.height
  const askingKbps =
    asking?.quality?.kbps ?? session?.transcode?.tiers.find((tier) => tier.height === askedHeight)?.kbps[1]

  const skip = () => {
    if (skipPrompt === 'credits') playNext(true)
    else if (art && session?.skip?.intro_end_ms != null) {
      art.currentTime = session.skip.intro_end_ms / 1000
      setSkipPrompt(null)
    }
  }

  const restart = () => {
    if (art) art.currentTime = 0
    setResumedFromMs(null)
  }

  const notice =
    codecError ??
    (audioIssue !== null
      ? `浏览器解不了${audioIssue ? ` ${audioIssue}${audioIssue.endsWith('条') ? '' : ' '}` : '这条'}音轨，只有画面没有声音。`
      : showCompatTip
        ? session?.browser_compat_hint ||
          '若浏览器无法直接解码 MKV / DTS / HEVC，可复制播放链接用 IINA / VLC 打开，或使用 Infuse 接入播放。'
        : null)

  const chrome = target && (
    <div className="mrd-player-chrome">
      <header className="mrd-player-bar" data-pinned={!source || notice !== null || undefined}>
        <div className="min-w-0 flex-1">
          <div className="flex items-center gap-2">
            <h2 className="truncate text-sm font-semibold sm:text-base">{target.title}</h2>
            {source ? (
              <span className="shrink-0 rounded-full bg-emerald-500/25 px-2 py-0.5 text-[10px] font-medium text-emerald-200">
                {badge}
              </span>
            ) : null}
          </div>
          <div className="mt-1 flex min-w-0 items-center gap-2 text-xs text-white/65">
            <span className="truncate">
              {[
                target.subtitle || session?.file_name,
                session ? formatBytes(session.size_bytes) : null,
                playingTrack && playingTrack !== audioPlan?.intended && audioIssue === null
                  ? `音轨 ${audioTrackLabel(playingTrack)}`
                  : null,
              ]
                .filter(Boolean)
                .join(' · ')}
            </span>
            {session ? (
              <MediaBadgeStrip
                placement="player"
                compact
                className="hidden shrink-0 sm:flex"
                specTags={session.spec_tags}
                streams={session.streams}
                probeStatus={session.probe_status}
              />
            ) : null}
          </div>
        </div>
        {session?.browser_compat_warning && !session.transcode ? (
          <button type="button" aria-label="编码说明" title="编码说明" onClick={() => setShowCompatTip((v) => !v)}>
            <InfoIcon size={18} />
          </button>
        ) : null}
        {session ? (
          <button type="button" aria-label="复制播放链接" title="复制播放链接" onClick={() => void copyDirectUrl()}>
            {isCopied() ? <CheckIcon size={18} /> : <CopyIcon size={18} />}
          </button>
        ) : null}
        <button type="button" aria-label="退出播放" title="退出播放" onClick={handleClose}>
          <XIcon size={20} />
        </button>
      </header>

      {errorMsg ? (
        <div className="m-auto max-w-md rounded-3xl border border-red-400/30 bg-[#1f0d10] p-6 text-center">
          <p className="text-sm font-semibold text-red-200">暂时无法发起播放</p>
          <p className="mt-2 text-xs leading-relaxed text-red-100/80">{errorMsg}</p>
          <button
            type="button"
            onClick={() => sessionMutation.mutate(target.fileId)}
            className="mt-4 rounded-xl bg-white/15 px-4 py-2 text-xs font-medium hover:bg-white/25"
          >
            重试连接
          </button>
        </div>
      ) : notice ? (
        <div className="mx-4 flex max-w-3xl flex-wrap items-center justify-between gap-x-4 gap-y-2 rounded-2xl border border-amber-300/25 bg-[#2a1f0c]/90 px-4 py-2.5 text-xs text-amber-100 sm:mx-auto">
          <p className="leading-relaxed">{notice}</p>
          <div className="flex shrink-0 gap-2 [&>button]:rounded-lg [&>button]:bg-amber-400/25 [&>button]:px-3 [&>button]:py-1 [&>button]:font-medium [&>button:hover]:bg-amber-400/35">
            {session?.transcode?.confirm ? (
              <button type="button" onClick={() => setAsking({ force: true })}>
                转码播放
              </button>
            ) : null}
            {session ? (
              <button type="button" onClick={() => void copyDirectUrl()}>
                {isCopied() ? '已复制到剪贴板' : '复制给外部播放器'}
              </button>
            ) : null}
          </div>
        </div>
      ) : null}

      {source && (skipPrompt || resumedFromMs) ? (
        <div className="mrd-player-prompt">
          {skipPrompt ? (
            <button type="button" onClick={skip}>
              <SkipForwardIcon size={15} />
              {skipPrompt === 'intro' ? '跳过片头' : '下一集'}
            </button>
          ) : (
            <button type="button" onClick={restart}>
              已续播 {formatPlaybackClock(resumedFromMs!)} · 从头看
            </button>
          )}
        </div>
      ) : null}
    </div>
  )

  return (
    <AnimatePresence>
      {target && (
        <motion.div
          initial={{ opacity: 0 }}
          animate={{ opacity: 1 }}
          exit={{ opacity: 0 }}
          className="mrd-player fixed inset-0 z-[120] bg-black text-white"
          data-danmaku={danmakuStatus ?? undefined}
          data-empty={!source || undefined}
        >
          <ArtStage onArt={setArt} onFail={() => setErrorMsg('播放器没有加载出来，请刷新页面再试')} />
          {art ? createPortal(chrome, art.template.$player) : chrome}
          {art && session
            ? createPortal(
                <DanmakuLayer
                  video={art.video}
                  mediaFileId={session.media_file_id}
                  options={danmaku}
                  onStatus={setDanmakuStatus}
                />,
                art.template.$danmuku,
              )
            : null}
          <ConfirmDialog
            open={asking !== null}
            title="在外网开启转码？"
            confirmLabel="开启转码"
            container={art?.template.$player}
            onClose={() => setAsking(null)}
            onConfirm={agree}
          >
            影片会由家里的网络上传
            {askingKbps ? `，每小时约 ${((askingKbps * 3600) / 8e6).toFixed(1)} GB` : ''}，可能产生大量上行流量。
          </ConfirmDialog>
        </motion.div>
      )}
    </AnimatePresence>
  )
}
