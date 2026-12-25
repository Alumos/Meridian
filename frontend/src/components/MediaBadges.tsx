import { useMemo, useState, type ReactNode } from 'react'
import { useQuery } from '@tanstack/react-query'
import {
  activeBadgesKey,
  fetchActiveBadges,
  type MediaSpecTags,
  type MediaStreamRecord,
  type PluginBadgeEntry,
  type PluginBadgesSpec,
} from '../lib/api'

export type BadgePlacement = 'card' | 'hero' | 'episode' | 'player'

export function useActiveMediaBadges(): PluginBadgesSpec | null {
  const query = useQuery({
    queryKey: activeBadgesKey,
    queryFn: fetchActiveBadges,
    staleTime: 60_000,
    retry: false,
    refetchInterval: 60_000,
  })

  return query.data?.active ? query.data.badges : null
}

function normalizeResolution(raw?: string | null, width?: number | null): string | null {
  if (width && width > 0) {
    if (width >= 7200) return '8k'
    if (width >= 3600) return '4k'
    if (width >= 2400) return '1440p'
    if (width >= 1800) return '1080p'
    if (width >= 1200) return '720p'
    if (width >= 900) return '576p'
    return '480p'
  }
  const s = (raw ?? '').trim().toLowerCase()
  if (!s) return null
  if (s.includes('8k') || s.includes('4320')) return '8k'
  if (s.includes('4k') || s.includes('2160') || s.includes('uhd')) return '4k'
  if (s.includes('1440')) return '1440p'
  if (s.includes('1080')) return '1080p'
  if (s.includes('720')) return '720p'
  if (s.includes('576')) return '576p'
  if (s.includes('480')) return '480p'
  return null
}

function normalizeDynamicRange(
  raw?: string | null,
  dvProfile?: number | null,
  isProbed = false,
): string | null {
  const s = (raw ?? '').trim().toUpperCase()
  if (dvProfile !== null && dvProfile !== undefined) {
    if (s.includes('HDR10+')) return 'dv_hdr10plus'
    if (s.includes('HDR10')) return 'dv_hdr10'
    return 'dv'
  }
  if (!s) return isProbed ? 'sdr' : null
  if (s.includes('DV') && s.includes('HDR10+')) return 'dv_hdr10plus'
  if (s.includes('DV') && s.includes('HDR10')) return 'dv_hdr10'
  if (s === 'DV' || s.includes('DOLBY VISION') || s.includes('DOVI')) return 'dv'
  if (s.includes('HDR10+')) return 'hdr10plus'
  if (s.includes('HDR10')) return 'hdr10'
  if (s.includes('HLG')) return 'hlg'
  if (s.includes('HDR')) return 'hdr'
  if (s === 'SDR') return 'sdr'
  return null
}

function normalizeVideoCodec(raw?: string | null): string | null {
  const s = (raw ?? '').trim().toLowerCase()
  if (!s) return null
  if (s.includes('hevc') || s.includes('265')) return 'hevc'
  if (s.includes('av1')) return 'av1'
  if (s.includes('264') || s.includes('avc')) return 'h264'
  if (s.includes('vp9')) return 'vp9'
  if (s.includes('vc-1') || s.includes('vc1')) return 'vc1'
  return null
}

function audioRank(key: string): number {
  switch (key) {
    case 'atmos':
      return 100
    case 'dtsx':
      return 95
    case 'truehd':
      return 90
    case 'dtshdma':
      return 85
    case 'dtshd':
      return 80
    case 'ddp':
      return 70
    case 'dts':
      return 65
    case 'flac':
      return 60
    case 'pcm':
      return 55
    case 'dd':
      return 50
    case 'opus':
      return 45
    case 'aac':
      return 40
    default:
      return 0
  }
}

function normalizeAudioFromText(codec?: string | null, profile?: string | null): string | null {
  const c = (codec ?? '').trim().toLowerCase()
  const p = (profile ?? '').trim().toLowerCase()
  const combined = `${c} ${p}`
  if (!combined.trim()) return null
  if (combined.includes('atmos')) return 'atmos'
  if (combined.includes('dts:x') || combined.includes('dts-x')) return 'dtsx'
  if (combined.includes('truehd')) return 'truehd'
  if (combined.includes('dts-hd') && combined.includes('ma')) return 'dtshdma'
  if (combined.includes('dts-hd')) return 'dtshd'
  if (combined.includes('dts')) return 'dts'
  if (combined.includes('ddp') || combined.includes('dd+') || combined.includes('eac3') || combined.includes('e-ac-3')) {
    return 'ddp'
  }
  if (combined.includes('ac3') || combined === 'dd' || combined.startsWith('dd.') || combined.includes('dolby digital')) {
    return 'dd'
  }
  if (combined.includes('flac')) return 'flac'
  if (combined.includes('opus')) return 'opus'
  if (combined.includes('aac')) return 'aac'
  if (combined.includes('pcm')) return 'pcm'
  return null
}

function normalizeChannels(layout?: string | null, channels?: number | null): string | null {
  const raw = (layout ?? '').trim().toLowerCase().split('(')[0].trim()
  if (raw === '7.1') return 'ch_7_1'
  if (raw === '6.1') return 'ch_6_1'
  if (raw === '5.1') return 'ch_5_1'
  if (raw === '2.1') return 'ch_2_1'
  if (raw === '2.0' || raw === 'stereo') return 'ch_2_0'
  if (raw === '1.0' || raw === 'mono') return 'ch_1_0'
  if (channels === 8) return 'ch_7_1'
  if (channels === 7) return 'ch_6_1'
  if (channels === 6) return 'ch_5_1'
  if (channels === 3) return 'ch_2_1'
  if (channels === 2) return 'ch_2_0'
  if (channels === 1) return 'ch_1_0'
  return null
}

function normalizeSource(raw?: string | null): string | null {
  const s = (raw ?? '').trim().toLowerCase()
  if (!s) return null
  if (s.includes('remux')) return 'remux'
  if (s.includes('uhd') && s.includes('blu')) return 'uhd_bluray'
  if (s.includes('blu') || s.includes('bdrip')) return 'bluray'
  if (s.includes('web-dl') || s.includes('webdl')) return 'webdl'
  if (s.includes('webrip')) return 'webrip'
  if (s.includes('hdtv')) return 'hdtv'
  if (s.includes('dvd')) return 'dvd'
  return null
}

function normalizeEdition(raw?: string | null): string | null {
  const s = (raw ?? '').trim().toLowerCase()
  if (!s) return null
  if (s.includes('imax') && s.includes('enhanced')) return 'imax_enhanced'
  if (s.includes('imax')) return 'imax'
  return null
}

function normalizeBitDepth(raw?: string | null, depth?: number | null): string | null {
  if (depth && depth >= 12) return 'bit12'
  if (depth && depth >= 10) return 'bit10'
  const s = (raw ?? '').trim().toLowerCase()
  if (s.includes('12')) return 'bit12'
  if (s.includes('10')) return 'bit10'
  return null
}

function pickAvailable(candidates: string[], available: Set<string>): string | null {
  for (const key of candidates) {
    if (available.has(key)) return key
  }
  return null
}

export function resolveMediaBadgeKeys({
  specTags,
  streams,
  probeStatus,
  probedOnly,
  availableKeys,
  compact = false,
  maxCount,
}: {
  specTags?: Partial<MediaSpecTags> | null
  streams?: MediaStreamRecord[] | null
  probeStatus?: string | null
  probedOnly: boolean
  availableKeys: Set<string>
  compact?: boolean
  maxCount?: number
}): string[] {
  if (probedOnly && probeStatus !== 'probed') {
    return []
  }

  const videoStream = streams?.find((s) => s.stream_type === 'video')
  const audioStreams = streams?.filter((s) => s.stream_type === 'audio') ?? []
  const isProbed = probeStatus === 'probed'

  const resKey = normalizeResolution(specTags?.resolution, videoStream?.width)
  const drKey = normalizeDynamicRange(
    videoStream?.dynamic_range ?? specTags?.dynamic_range,
    videoStream?.dv_profile,
    isProbed && Boolean(videoStream || specTags?.video_codec),
  )
  const vCodecKey = normalizeVideoCodec(videoStream?.codec_name ?? specTags?.video_codec)
  const bitDepthKey = normalizeBitDepth(specTags?.bit_depth, videoStream?.bit_depth)

  let bestAudioKey: string | null = null
  let bestAudioChannels: string | null = null
  if (audioStreams.length > 0) {
    for (const audio of audioStreams) {
      const k = normalizeAudioFromText(audio.codec_name, `${audio.codec_profile ?? ''} ${audio.title ?? ''}`)
      const ch = normalizeChannels(audio.channel_layout, audio.channels)
      if (!bestAudioKey || (k && audioRank(k) > audioRank(bestAudioKey))) {
        if (k) bestAudioKey = k
        if (ch) bestAudioChannels = ch
      } else if (!bestAudioChannels && ch) {
        bestAudioChannels = ch
      }
    }
  }
  if (!bestAudioKey) {
    bestAudioKey = normalizeAudioFromText(specTags?.audio_codec, null)
  }
  if (!bestAudioChannels) {
    bestAudioChannels = normalizeChannels(specTags?.audio_channels, null)
  }

  const sourceKey = normalizeSource(specTags?.source)
  const editionKey = normalizeEdition(specTags?.edition)
  const hasZhSub =
    Boolean(streams?.some((s) => s.stream_type === 'subtitle' && s.language === 'zh')) ||
    Boolean(specTags?.subtitle_tag && specTags.subtitle_tag.includes('中'))

  const picked: string[] = []
  const push = (key: string | null) => {
    if (key && availableKeys.has(key) && !picked.includes(key)) {
      picked.push(key)
    }
  }

  // 1. Resolution
  push(resKey)

  // 2. Source & Edition
  push(sourceKey)
  if (editionKey === 'imax_enhanced') {
    push(pickAvailable(['imax_enhanced', 'imax'], availableKeys))
  } else {
    push(editionKey)
  }

  // 3. Visual HDR / Dolby Vision + Combo (e.g. Xperience Atmos+Vision)
  const isDv = drKey === 'dv' || drKey === 'dv_hdr10' || drKey === 'dv_hdr10plus'
  let consumedAudio = false
  if (isDv && bestAudioKey === 'atmos' && availableKeys.has('dv_atmos')) {
    if (drKey === 'dv_hdr10plus' && availableKeys.has('dv_hdr10plus')) push('dv_hdr10plus')
    else if (drKey === 'dv_hdr10' && availableKeys.has('dv_hdr10')) push('dv_hdr10')
    push('dv_atmos')
    consumedAudio = true
  } else if (isDv && bestAudioKey === 'truehd' && availableKeys.has('dv_truehd')) {
    push('dv_truehd')
    consumedAudio = true
  } else if (isDv && (bestAudioKey === 'dd' || bestAudioKey === 'ddp') && availableKeys.has('dv_dd')) {
    push('dv_dd')
    consumedAudio = true
  } else if (drKey === 'dv_hdr10plus') {
    if (availableKeys.has('dv_hdr10plus')) {
      push('dv_hdr10plus')
    } else {
      push(pickAvailable(['dv', 'dv_hdr10'], availableKeys))
      push(pickAvailable(['hdr10plus', 'hdr10', 'hdr'], availableKeys))
    }
  } else if (drKey === 'dv_hdr10') {
    if (availableKeys.has('dv_hdr10')) {
      push('dv_hdr10')
    } else {
      push('dv')
      push(pickAvailable(['hdr10', 'hdr'], availableKeys))
    }
  } else if (drKey === 'hdr10plus') {
    push(pickAvailable(['hdr10plus', 'hdr10', 'hdr'], availableKeys))
  } else if (drKey === 'hdr10') {
    push(pickAvailable(['hdr10', 'hdr'], availableKeys))
  } else if (drKey === 'hlg') {
    push(pickAvailable(['hlg', 'hdr'], availableKeys))
  } else {
    push(drKey)
  }

  // 4. Audio Codec & Channels
  if (!consumedAudio && bestAudioKey) {
    if (bestAudioKey === 'dtshdma') push(pickAvailable(['dtshdma', 'dtshd', 'dts'], availableKeys))
    else if (bestAudioKey === 'dtshd') push(pickAvailable(['dtshd', 'dts'], availableKeys))
    else if (bestAudioKey === 'dtsx') push(pickAvailable(['dtsx', 'dtshdma', 'dts'], availableKeys))
    else if (bestAudioKey === 'ddp') push(pickAvailable(['ddp', 'dd'], availableKeys))
    else if (bestAudioKey === 'truehd') push(pickAvailable(['truehd', 'atmos'], availableKeys))
    else push(bestAudioKey)
  }
  if (!compact) {
    push(bestAudioChannels)
  }

  // 5. Video Codec & Bit Depth & Subtitle
  push(vCodecKey)
  if (!compact) {
    push(bitDepthKey)
    if (hasZhSub) push('sub_zh')
  }

  if (maxCount && picked.length > maxCount) {
    return picked.slice(0, maxCount)
  }
  return picked
}

function sizeClass(size: PluginBadgesSpec['size'], compact: boolean): string {
  if (compact) return 'h-[18px] max-w-[68px]'
  switch (size) {
    case 'compact':
      return 'h-[20px] max-w-[78px]'
    case 'large':
      return 'h-[26px] max-w-[104px]'
    case 'medium':
    default:
      return 'h-[22px] max-w-[88px]'
  }
}

function BadgeChip({
  entry,
  compact,
  size,
}: {
  entry: PluginBadgeEntry
  compact: boolean
  size: PluginBadgesSpec['size']
}) {
  const [imgFailed, setImgFailed] = useState(false)

  if (entry.image_url && !imgFailed) {
    return (
      <img
        src={entry.image_url}
        alt={entry.label}
        title={entry.label}
        loading="lazy"
        referrerPolicy="no-referrer"
        onError={() => setImgFailed(true)}
        className={`${sizeClass(size, compact)} w-auto shrink-0 select-none object-contain drop-shadow-[0_1px_3px_rgba(0,0,0,0.45)]`}
      />
    )
  }

  return (
    <span
      className={`inline-flex shrink-0 items-center rounded-md border px-1.5 font-semibold tracking-tight backdrop-blur-md ${
        compact ? 'py-0.5 text-[9px] leading-none' : 'py-0.5 text-[10px] leading-tight'
      }`}
      style={{
        backgroundColor: entry.bg_color ?? 'rgba(15, 23, 42, 0.72)',
        color: entry.text_color ?? '#f8fafc',
        borderColor: entry.border_color ?? 'rgba(255, 255, 255, 0.22)',
      }}
    >
      {entry.label}
    </span>
  )
}

export function MediaBadgeStrip({
  placement,
  specTags,
  streams,
  probeStatus,
  compact = false,
  maxCount,
  className = '',
  fallback = null,
}: {
  placement: BadgePlacement
  specTags?: Partial<MediaSpecTags> | null
  streams?: MediaStreamRecord[] | null
  probeStatus?: string | null
  compact?: boolean
  maxCount?: number
  className?: string
  fallback?: ReactNode
}) {
  const spec = useActiveMediaBadges()

  const enabledPlacement = spec
    ? placement === 'card'
      ? spec.show_on_cards
      : placement === 'hero'
        ? spec.show_on_hero
        : placement === 'episode'
          ? spec.show_on_episodes
          : spec.show_on_player
    : false

  const availableKeys = useMemo(
    () => new Set(spec ? Object.keys(spec.badges) : []),
    [spec],
  )

  const keys = useMemo(() => {
    if (!spec || !enabledPlacement) return []
    return resolveMediaBadgeKeys({
      specTags,
      streams,
      probeStatus,
      probedOnly: spec.probed_only,
      availableKeys,
      compact,
      maxCount,
    })
  }, [spec, enabledPlacement, specTags, streams, probeStatus, availableKeys, compact, maxCount])

  if (!spec || !enabledPlacement) {
    return <>{fallback}</>
  }

  if (keys.length === 0) {
    if (spec.probed_only && probeStatus !== 'probed') {
      return <>{fallback}</>
    }
    return <>{fallback}</>
  }

  return (
    <span className={`inline-flex flex-wrap items-center gap-1.5 ${className}`}>
      {keys.map((key) => {
        const entry = spec.badges[key]
        return entry ? (
          <BadgeChip
            key={`${key}:${entry.image_url ?? ''}`}
            entry={entry}
            compact={compact}
            size={spec.size}
          />
        ) : null
      })}
    </span>
  )
}
