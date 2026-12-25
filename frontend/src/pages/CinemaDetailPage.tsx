import { useEffect, useMemo, useState } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import { Button, LinkButton } from '../components/Button'
import { CinemaNavBar } from '../components/CinemaNavBar'
import { CinemaPlayerOverlay, type ActivePlaybackTarget } from '../components/CinemaPlayerOverlay'
import { GlassSelect } from '../components/GlassSelect'
import { POSTER_GRID, PosterCard, TitleArtwork } from '../components/MediaCards'
import { MediaBadgeStrip } from '../components/MediaBadges'
import { SkipRulesModal } from '../components/SkipRulesModal'
import { ThumbHashImage } from '../components/ThumbHashImage'
import {
  CheckCircleIcon,
  CheckIcon,
  CopyIcon,
  HeartIcon,
  PlayIcon,
  SkipForwardIcon,
  SparklesIcon,
} from '../components/Icons'
import {
  ApiClientError,
  createPlaybackSession,
  fetchCinemaItemDetail,
  fetchCollection,
  fetchItemRatings,
  formatBytes,
  formatDurationMs,
  formatPlaybackClock,
  markMediaPlayed,
  mediaImageUrl,
  probeMediaFile,
  setCinemaFavorite,
  setMediaFileLock,
  translateMediaItemWithAi,
  type CinemaItemDetailResponse,
  type SessionUserInfo,
} from '../lib/api'
import { POSTER_TRANSITION_NAME, openedPoster } from '../lib/posterTransition'
import { absoluteUrl, errorText, tmdbUrl } from '../lib/format'
import { useCopiedFlag } from '../lib/hooks'

/** Episodes rendered at once; longer seasons get range buttons. */
const EPISODE_PAGE = 50

const DETAIL_GRID =
  'relative z-10 grid grid-cols-1 gap-6 p-6 text-white sm:p-10 md:grid-cols-[210px_minmax(0,1fr)] lg:grid-cols-[240px_minmax(0,1fr)]'

function DetailPoster({ src, title, thumbhash }: { src: string | null; title: string; thumbhash?: string }) {
  return (
    <div
      className="mx-auto w-44 shrink-0 self-start overflow-hidden rounded-2xl border border-white/15 bg-slate-900 shadow-2xl md:mx-0 md:w-full"
      style={{ viewTransitionName: POSTER_TRANSITION_NAME }}
    >
      {src ? (
        <ThumbHashImage
          src={src}
          alt={title}
          thumbhash={thumbhash}
          wrapperClassName="block aspect-[2/3] h-full w-full"
          className="h-full w-full object-cover"
        />
      ) : (
        <div className="flex aspect-[2/3] items-center justify-center p-4 text-center text-xs text-white/60">
          {title}
        </div>
      )}
    </div>
  )
}

/** `TMDb` statuses worth showing; a released film needs none. */
const STATUS_LABELS: Record<string, string> = {
  'Returning Series': '连载中',
  Ended: '已完结',
  Canceled: '已取消',
  'In Production': '制作中',
  Planned: '筹备中',
  Pilot: '试播',
}

function MetaLine({ detail }: { detail: CinemaItemDetailResponse }) {
  const { item } = detail
  // A library is often named after a genre.
  const facts = [
    ...new Set([
      item.release_year,
      detail.library_name,
      detail.series_status && STATUS_LABELS[detail.series_status],
      ...detail.genres,
    ]),
  ].filter(Boolean)
  const links = [
    item.douban_id && { label: '豆瓣', href: `https://movie.douban.com/subject/${item.douban_id}/` },
    item.bangumi_id && { label: 'Bangumi', href: `https://bgm.tv/subject/${item.bangumi_id}` },
  ].filter((l): l is { label: string; href: string } => Boolean(l))
  return (
    <p className="flex flex-wrap items-center text-sm text-white/75 [&>:not(:last-child)]:after:mx-2 [&>:not(:last-child)]:after:text-white/35 [&>:not(:last-child)]:after:content-['·']">
      {facts.map((fact) => (
        <span key={fact}>{fact}</span>
      ))}
      {links.map((l) => (
        <span key={l.href}>
          <a href={l.href} target="_blank" rel="noreferrer" className="hover:text-white hover:underline">
            {l.label}
          </a>
        </span>
      ))}
    </p>
  )
}

const SITE_MARK = 'rounded-[5px] px-1.5 py-1 text-[11px] font-black leading-none'

/** Scores by site; the IMDb and TMDB marks open the work there, also when it has no score. */
function RatingRow({ item, tomatoes }: { item: CinemaItemDetailResponse['item']; tomatoes?: number | null }) {
  const sites = [
    item.imdb_id && {
      mark: <span className={`${SITE_MARK} bg-[#f5c518] tracking-tight text-black`}>IMDb</span>,
      score: item.rating_imdb?.toFixed(1),
      href: `https://www.imdb.com/title/${item.imdb_id}/`,
    },
    tomatoes && {
      mark: (
        <span role="img" aria-label="烂番茄" title="烂番茄" className="text-lg leading-none">
          🍅
        </span>
      ),
      score: `${tomatoes}%`,
      href: null,
    },
    (item.media_source === 'tmdb' || item.rating_tmdb) && {
      mark: (
        <span className={`${SITE_MARK} bg-linear-to-r from-[#90cea1] to-[#01b4e4] text-[#0d253f]`}>TMDB</span>
      ),
      score: item.rating_tmdb ? item.rating_tmdb.toFixed(1) : null,
      href: item.media_source === 'tmdb' ? tmdbUrl(item.media_kind, item.media_external_id) : null,
    },
  ].filter((site) => !!site)
  if (sites.length === 0) return null
  return (
    <div className="flex flex-wrap items-center gap-x-5 gap-y-2 text-base font-semibold tabular-nums">
      {sites.map(({ mark, score, href }, i) =>
        href ? (
          <a
            key={i}
            href={href}
            target="_blank"
            rel="noreferrer"
            className="flex items-center gap-2 transition-opacity hover:opacity-80"
          >
            {mark}
            {score}
          </a>
        ) : (
          <span key={i} className="flex items-center gap-2">
            {mark}
            {score}
          </span>
        ),
      )}
    </div>
  )
}

/** Other films of the same series that are in the library. */
function SeriesShelf({ itemId, collection }: { itemId: string; collection?: { id: number; name: string } | null }) {
  const query = useQuery({
    queryKey: ['cinema', 'collection', String(collection?.id)],
    queryFn: () => fetchCollection(collection!.id),
    enabled: Boolean(collection),
  })
  const others = query.data?.items.filter((card) => card.id !== itemId) ?? []
  if (!collection || others.length === 0) return null
  return (
    <section className="space-y-3.5">
      <Link
        to="/cinema/collection/$collectionId"
        params={{ collectionId: String(collection.id) }}
        className="text-base font-semibold tracking-tight hover:text-[var(--mrd-accent)]"
      >
        {collection.name}
      </Link>
      <div className={POSTER_GRID}>
        {others.map((card) => (
          <PosterCard key={card.id} card={card} />
        ))}
      </div>
    </section>
  )
}

export function CinemaDetailPage({
  user,
  itemId,
}: {
  user: SessionUserInfo
  itemId: string
}) {
  const queryClient = useQueryClient()
  const [selectedFileId, setSelectedFileId] = useState<string>('')
  const [selectedSeason, setSelectedSeason] = useState<number | null>(null)
  const [activePlayback, setActivePlayback] = useState<ActivePlaybackTarget | null>(null)
  const { isCopied, copy } = useCopiedFlag()
  const [skipRulesOpen, setSkipRulesOpen] = useState(false)
  const [aiTranslateNotice, setAiTranslateNotice] = useState<{
    kind: 'ok' | 'err'
    text: string
  } | null>(null)
  const isAdmin = user.role === 'super_admin'

  const detailQuery = useQuery({
    queryKey: ['cinema', 'item', itemId],
    queryFn: () => fetchCinemaItemDetail(itemId),
  })

  const ratingsQuery = useQuery({
    queryKey: ['cinema', 'ratings', itemId],
    queryFn: () => fetchItemRatings(itemId),
    staleTime: 60 * 60 * 1000,
    retry: false,
  })

  const detail = detailQuery.data
  const opened = openedPoster(itemId)

  useEffect(() => {
    if (!detail) return
    if (!selectedFileId || !detail.files.some((f) => f.id === selectedFileId)) {
      setSelectedFileId(detail.primary_file_id ?? detail.files[0]?.id ?? '')
    }
    if (selectedSeason === null && detail.seasons.length > 0) {
      const firstRegular =
        detail.seasons.find((s) => s.season_number > 0) ?? detail.seasons[0]
      setSelectedSeason(firstRegular?.season_number ?? null)
    }
  }, [detail, selectedFileId, selectedSeason])

  const selectedFile = useMemo(
    () => detail?.files.find((f) => f.id === selectedFileId) ?? detail?.files[0] ?? null,
    [detail?.files, selectedFileId],
  )

  const selectedProgress = selectedFile ? detail?.progress_by_file[selectedFile.id] : undefined
  const selectedStreams = selectedFile ? (detail?.streams_by_file[selectedFile.id] ?? []) : []

  const seasonEpisodes = useMemo(() => {
    if (!detail) return []
    if (selectedSeason === null) return detail.episodes
    return detail.episodes.filter((ep) => ep.season_number === selectedSeason)
  }, [detail, selectedSeason])

  // Long seasons are shown EPISODE_PAGE at a time; by default the page holding the first
  // episode not yet watched, so resuming a 500-episode season needs no scrolling.
  const [rangeChoice, setRangeChoice] = useState<{ season: number | null; page: number } | null>(
    null,
  )
  const episodePages = Math.ceil(seasonEpisodes.length / EPISODE_PAGE)
  const resumePage = Math.max(
    0,
    Math.floor(seasonEpisodes.findIndex((ep) => !ep.is_played) / EPISODE_PAGE),
  )
  const episodePage = Math.min(
    rangeChoice && rangeChoice.season === selectedSeason ? rangeChoice.page : resumePage,
    Math.max(0, episodePages - 1),
  )
  const pageStart = episodePage * EPISODE_PAGE
  const pageEpisodes = seasonEpisodes.slice(pageStart, pageStart + EPISODE_PAGE)

  const playedMutation = useMutation({
    mutationFn: (isPlayed: boolean) =>
      markMediaPlayed(itemId, {
        media_file_id: detail?.item.media_kind === 'movie' ? selectedFile?.id : undefined,
        is_played: isPlayed,
      }),
    onSuccess: () => {
      void queryClient.invalidateQueries({ queryKey: ['cinema', 'item', itemId] })
      void queryClient.invalidateQueries({ queryKey: ['cinema', 'home'] })
    },
  })

  const favoriteMutation = useMutation({
    mutationFn: (favorite: boolean) => setCinemaFavorite(itemId, favorite),
    onSuccess: () => {
      void queryClient.invalidateQueries({ queryKey: ['cinema', 'item', itemId] })
      void queryClient.invalidateQueries({ queryKey: ['cinema', 'home'] })
    },
  })

  const translateMutation = useMutation({
    mutationFn: () => translateMediaItemWithAi(itemId),
    onSuccess: (res) => {
      setAiTranslateNotice({ kind: 'ok', text: res.message })
      void queryClient.invalidateQueries({ queryKey: ['cinema', 'item', itemId] })
      void queryClient.invalidateQueries({ queryKey: ['cinema', 'home'] })
    },
    onError: (err) => {
      setAiTranslateNotice({
        kind: 'err',
        text: errorText(err, 'AI 元数据翻译请求失败，请检查 AI 设置。'),
      })
    },
  })

  const probeMutation = useMutation({
    mutationFn: probeMediaFile,
    onSuccess: () => void queryClient.invalidateQueries({ queryKey: ['cinema', 'item', itemId] }),
  })

  const lockMutation = useMutation({
    mutationFn: (file: { id: string; locked: boolean }) => setMediaFileLock(file.id, file.locked),
    onSuccess: () => void queryClient.invalidateQueries({ queryKey: ['cinema', 'item', itemId] }),
  })

  const copyDirectUrl = async (fileId: string) => {
    try {
      const session = await createPlaybackSession(fileId)
      await copy(absoluteUrl(session.play_url))
    } catch {
      // Ignore clipboard failure cleanly.
    }
  }

  const refreshDetail = () => {
    void queryClient.invalidateQueries({ queryKey: ['cinema', 'item', itemId] })
    void queryClient.invalidateQueries({ queryKey: ['cinema', 'home'] })
  }

  const launchEpisode = (idx: number) => {
    const ep = seasonEpisodes[idx]
    if (!detail || !ep?.primary_file_id) return
    const next = seasonEpisodes.findIndex((candidate, i) => i > idx && candidate.primary_file_id)
    const code = `S${String(ep.season_number).padStart(2, '0')}E${String(ep.episode_number).padStart(2, '0')}`
    setActivePlayback({
      fileId: ep.primary_file_id,
      title: detail.item.title,
      subtitle: `${code} ${ep.title ?? ''}`.trim(),
      onNext: next < 0 ? undefined : () => launchEpisode(next),
    })
  }

  const launchFile = (fileId: string) => {
    const idx = seasonEpisodes.findIndex((ep) => ep.primary_file_id === fileId)
    if (idx >= 0) launchEpisode(idx)
    else if (detail) setActivePlayback({ fileId, title: detail.item.title, subtitle: detail.item.release_year?.toString() })
  }

  const backdropUrl = mediaImageUrl(detail?.item.backdrop_path ?? detail?.item.poster_path)
  const posterUrl = mediaImageUrl(detail?.item.poster_path, 360)
  const anyPlayed =
    detail?.item.media_kind === 'movie'
      ? Boolean(selectedProgress?.is_played)
      : detail?.episodes.some((e) => e.is_played) ?? false

  return (
    <div className="relative min-h-screen pb-16">
      <div className="mrd-ambient-bg" />

      <CinemaNavBar user={user} showFilters={false} backToCinema />

      <main className="mx-auto mt-4 max-w-[1440px] px-4 sm:px-8">
        {detailQuery.isLoading && opened ? (
          <section
            aria-busy
            className="overflow-hidden rounded-[28px] border shadow-2xl"
            style={{ borderColor: 'var(--mrd-border-subtle)', backgroundColor: 'rgb(8,12,22)' }}
          >
            <div className={DETAIL_GRID}>
              <DetailPoster src={opened.src} title={opened.title} thumbhash={opened.thumbhash} />
              <p className="self-end text-3xl font-semibold tracking-tight">{opened.title}</p>
            </div>
          </section>
        ) : detailQuery.isLoading ? (
          <div className="mrd-surface rounded-[28px] p-12 text-center text-sm" style={{ color: 'var(--mrd-text-secondary)' }}>
            正在载入影视详情…
          </div>
        ) : !detail ? (
          <div className="mrd-surface rounded-[28px] p-12 text-center">
            <p className="text-base font-semibold">未找到该影视条目</p>
            <LinkButton variant="primary" className="mt-4" to="/cinema">
              返回影院首页
            </LinkButton>
          </div>
        ) : (
          <div className="space-y-8">
            {/* Hero Detail Header */}
            <section
              className="relative overflow-hidden rounded-[28px] border shadow-2xl"
              style={{ borderColor: 'var(--mrd-border-subtle)' }}
            >
              {backdropUrl ? (
                <ThumbHashImage
                  src={backdropUrl}
                  alt={detail.item.title}
                  thumbhash={
                    detail.item.backdrop_path ? detail.backdrop_thumbhash : detail.poster_thumbhash
                  }
                  wrapperClassName="absolute inset-0 block h-full w-full"
                  className="h-full w-full object-cover object-center"
                />
              ) : null}
              <div
                className="absolute inset-0"
                style={{
                  background:
                    'linear-gradient(180deg, rgba(8,12,22,0.55) 0%, rgba(8,12,22,0.88) 55%, rgba(8,12,22,0.96) 100%)',
                }}
              />

              <div className={DETAIL_GRID}>
                {/* Poster */}
                <DetailPoster src={posterUrl} title={detail.item.title} thumbhash={detail.poster_thumbhash} />

                {/* Metadata & Actions */}
                <div className="flex min-w-0 flex-col justify-end space-y-4 wrap-anywhere">
                  <div>
                    <TitleArtwork
                      logoSha={detail.item.metadata_json?.logo_sha}
                      title={detail.item.title}
                      headingClassName="text-3xl font-bold tracking-tight sm:text-4xl"
                      imgClassName="max-h-20 w-auto max-w-[min(85%,22rem)] object-contain object-left drop-shadow-[0_4px_16px_rgba(0,0,0,0.65)] sm:max-h-24 sm:max-w-[26rem]"
                    />
                    {detail.item.original_title && detail.item.original_title !== detail.item.title ? (
                      <p className="mt-1 text-sm text-white/70">{detail.item.original_title}</p>
                    ) : null}
                    {detail.tagline ? (
                      <p className="mt-1.5 text-xs italic text-white/65">“{detail.tagline}”</p>
                    ) : null}
                  </div>

                  <div className="space-y-2.5">
                    <MetaLine detail={detail} />
                    <RatingRow item={detail.item} tomatoes={ratingsQuery.data?.tomatoes} />
                  </div>

                  {selectedFile ? (
                    <MediaBadgeStrip
                      placement="hero"
                      specTags={selectedFile.spec_tags}
                      streams={selectedStreams}
                      probeStatus={selectedFile.probe_status}
                      className="pt-0.5"
                    />
                  ) : null}

                  {detail.item.overview ? (
                    <p className="max-w-3xl text-xs leading-relaxed text-white/85 sm:text-sm">
                      {detail.item.overview}
                    </p>
                  ) : null}

                  {/* Primary Action Bar */}
                  <div className="flex flex-wrap items-center gap-3 pt-1">
                    {selectedFile ? (
                      <button
                        type="button"
                        onClick={() => launchFile(selectedFile.id)}
                        className="flex cursor-pointer items-center gap-2 rounded-2xl bg-white px-5 py-2.5 text-sm font-semibold text-slate-950 shadow-lg transition-transform hover:scale-[1.02]"
                      >
                        <PlayIcon size={16} />
                        <span>
                          {selectedProgress && selectedProgress.position_ms >= 5000 && !selectedProgress.is_played
                            ? `继续观看 · ${formatPlaybackClock(selectedProgress.position_ms)}`
                            : '立即播放'}
                        </span>
                      </button>
                    ) : null}

                    <button
                      type="button"
                      aria-label={detail.is_favorite ? '取消收藏' : '收藏'}
                      title={detail.is_favorite ? '取消收藏' : '收藏'}
                      disabled={favoriteMutation.isPending}
                      onClick={() => favoriteMutation.mutate(!detail.is_favorite)}
                      className={`flex cursor-pointer items-center rounded-2xl border border-white/25 bg-white/12 p-2.5 backdrop-blur-md transition-colors hover:bg-white/20 ${
                        detail.is_favorite ? 'text-rose-400' : 'text-white'
                      }`}
                    >
                      <HeartIcon size={16} filled={detail.is_favorite} />
                    </button>

                    <button
                      type="button"
                      disabled={playedMutation.isPending}
                      onClick={() => playedMutation.mutate(!anyPlayed)}
                      className="flex cursor-pointer items-center gap-1.5 rounded-2xl border border-white/25 bg-white/12 px-4 py-2.5 text-xs font-medium text-white backdrop-blur-md transition-colors hover:bg-white/20"
                    >
                      <CheckCircleIcon size={15} />
                      <span>{anyPlayed ? '已观看 · 点此取消' : '标为已看'}</span>
                    </button>

                    {selectedFile ? (
                      <button
                        type="button"
                        onClick={() => void copyDirectUrl(selectedFile.id)}
                        className="flex cursor-pointer items-center gap-1.5 rounded-2xl border border-white/20 bg-white/10 px-4 py-2.5 text-xs font-medium text-white/90 transition-colors hover:bg-white/20"
                      >
                        {isCopied() ? <CheckIcon size={14} /> : <CopyIcon size={14} />}
                        <span>{isCopied() ? '已复制播放链接' : '复制播放链接'}</span>
                      </button>
                    ) : null}

                    {isAdmin ? (
                      <button
                        type="button"
                        disabled={translateMutation.isPending}
                        onClick={() => {
                          setAiTranslateNotice(null)
                          translateMutation.mutate()
                        }}
                        className="flex cursor-pointer items-center gap-1.5 rounded-2xl border border-white/20 bg-white/10 px-4 py-2.5 text-xs font-medium text-white/90 transition-colors hover:bg-white/20 disabled:opacity-55"
                      >
                        <SparklesIcon
                          size={14}
                          className={translateMutation.isPending ? 'animate-pulse' : undefined}
                        />
                        <span>{translateMutation.isPending ? 'AI 翻译中…' : 'AI 补全中文'}</span>
                      </button>
                    ) : null}

                    {isAdmin ? (
                      <button
                        type="button"
                        onClick={() => setSkipRulesOpen(true)}
                        className="flex cursor-pointer items-center gap-1.5 rounded-2xl border border-white/20 bg-white/10 px-4 py-2.5 text-xs font-medium text-white/90 transition-colors hover:bg-white/20"
                      >
                        <SkipForwardIcon size={14} />
                        <span>片头片尾</span>
                      </button>
                    ) : null}

                    {detail.files.length > 1 ? (
                      <div className="w-60 text-slate-900 dark:text-white">
                        <GlassSelect
                          value={selectedFileId}
                          onChange={setSelectedFileId}
                          options={detail.files.map((f, idx) => ({
                            value: f.id,
                            label: `版本 ${idx + 1} · ${f.spec_tags.resolution ?? ''} (${formatBytes(f.size_bytes)})`.trim(),
                          }))}
                        />
                      </div>
                    ) : null}
                  </div>

                  {aiTranslateNotice ? (
                    <div
                      className="max-w-2xl rounded-xl border px-3.5 py-2 text-xs backdrop-blur-md"
                      style={{
                        backgroundColor:
                          aiTranslateNotice.kind === 'ok'
                            ? 'rgba(16, 185, 129, 0.18)'
                            : 'rgba(239, 68, 68, 0.20)',
                        borderColor:
                          aiTranslateNotice.kind === 'ok'
                            ? 'rgba(52, 211, 153, 0.45)'
                            : 'rgba(248, 113, 113, 0.45)',
                        color: aiTranslateNotice.kind === 'ok' ? '#a7f3d0' : '#fecaca',
                      }}
                    >
                      {aiTranslateNotice.text}
                    </div>
                  ) : null}
                </div>
              </div>
            </section>

            {/* Seasons & Episodes Section */}
            {(detail.seasons.length > 0 || detail.episodes.length > 0) && (
              <section className="mrd-surface space-y-4 rounded-[24px] p-5 sm:p-6">
                <div className="flex flex-wrap items-center justify-between gap-3">
                  <h2 className="text-base font-semibold tracking-tight">分季选集</h2>
                  <div className="flex flex-wrap gap-1.5">
                    {detail.seasons.map((s) => {
                      const active = selectedSeason === s.season_number
                      return (
                        <button
                          key={s.id}
                          type="button"
                          onClick={() => setSelectedSeason(s.season_number)}
                          className="cursor-pointer rounded-xl px-3 py-1.5 text-xs font-medium transition-colors"
                          style={{
                            backgroundColor: active ? 'var(--mrd-accent)' : 'var(--mrd-bg-subtle)',
                            color: active ? '#ffffff' : 'var(--mrd-text-secondary)',
                          }}
                        >
                          {s.season_number === 0
                            ? '特别篇'
                            : s.title || `第 ${s.season_number} 季`}
                        </button>
                      )
                    })}
                  </div>
                </div>

                {episodePages > 1 ? (
                  <div className="flex flex-wrap gap-1.5">
                    {Array.from({ length: episodePages }, (_, page) => {
                      const first = seasonEpisodes[page * EPISODE_PAGE]
                      const last =
                        seasonEpisodes[Math.min(seasonEpisodes.length, (page + 1) * EPISODE_PAGE) - 1]
                      const active = page === episodePage
                      return (
                        <button
                          key={page}
                          type="button"
                          onClick={() => setRangeChoice({ season: selectedSeason, page })}
                          className="cursor-pointer rounded-lg px-2.5 py-1 text-[11px] font-medium tabular-nums transition-colors"
                          style={{
                            backgroundColor: active ? 'var(--mrd-accent-soft)' : 'transparent',
                            color: active ? 'var(--mrd-accent)' : 'var(--mrd-text-secondary)',
                          }}
                        >
                          {first.episode_number}–{last.episode_number}
                        </button>
                      )
                    })}
                  </div>
                ) : null}

                {seasonEpisodes.length === 0 ? (
                  <p className="text-xs" style={{ color: 'var(--mrd-text-tertiary)' }}>
                    当前季暂无已入库可播分集。
                  </p>
                ) : (
                  <div className="grid gap-3 md:grid-cols-2">
                    {pageEpisodes.map((ep, i) => {
                      const idx = pageStart + i
                      const stillUrl = mediaImageUrl(ep.still_path ?? detail.item.backdrop_path, 360)
                      const epPct =
                        ep.duration_ms && ep.duration_ms > 0 && ep.position_ms > 0 && !ep.is_played
                          ? Math.min(100, Math.round((ep.position_ms / ep.duration_ms) * 100))
                          : 0
                      return (
                        <div
                          key={ep.id}
                          className="flex gap-3 rounded-2xl border p-3 transition-colors"
                          style={{
                            backgroundColor: 'var(--mrd-bg-subtle)',
                            borderColor: 'var(--mrd-border-subtle)',
                          }}
                        >
                          <button
                            type="button"
                            disabled={!ep.primary_file_id}
                            onClick={() => launchEpisode(idx)}
                            className="group relative h-20 w-36 shrink-0 cursor-pointer overflow-hidden rounded-xl bg-slate-900 disabled:cursor-not-allowed disabled:opacity-50"
                          >
                            {stillUrl ? (
                              <ThumbHashImage
                                src={stillUrl}
                                alt={ep.title ?? ''}
                                thumbhash={
                                  ep.still_path ? ep.still_thumbhash : detail.backdrop_thumbhash
                                }
                                loading="lazy"
                                decoding="async"
                                className="h-full w-full object-cover group-hover:scale-105"
                              />
                            ) : null}
                            <div className="absolute inset-0 flex items-center justify-center bg-black/30 opacity-0 transition-opacity group-hover:opacity-100">
                              <span className="flex h-8 w-8 items-center justify-center rounded-full bg-white text-slate-900">
                                <PlayIcon size={14} />
                              </span>
                            </div>
                            {epPct > 0 ? (
                              <div className="absolute bottom-0 left-0 right-0 h-1 bg-black/40">
                                <div
                                  className="h-full"
                                  style={{ width: `${epPct}%`, backgroundColor: 'var(--mrd-accent)' }}
                                />
                              </div>
                            ) : null}
                          </button>

                          <div className="min-w-0 flex-1">
                            <div className="flex items-center justify-between gap-2">
                              <p className="truncate text-xs font-semibold">
                                第 {ep.episode_number} 集 · {ep.title || '未命名剧集'}
                              </p>
                              {ep.is_played ? (
                                <span
                                  className="shrink-0 text-[10px] font-medium"
                                  style={{ color: 'var(--mrd-success)' }}
                                >
                                  已看
                                </span>
                              ) : null}
                            </div>
                            <p className="mt-1 line-clamp-2 text-[11px] leading-relaxed" style={{ color: 'var(--mrd-text-secondary)' }}>
                              {ep.overview || '暂无分集简介'}
                            </p>
                            <div className="mt-1.5 flex flex-wrap items-center gap-2 text-[10px]" style={{ color: 'var(--mrd-text-tertiary)' }}>
                              {ep.duration_ms ? (
                                <span>{formatDurationMs(ep.duration_ms)}</span>
                              ) : ep.runtime_sec ? (
                                <span>{ep.runtime_sec} 分钟</span>
                              ) : null}
                              <MediaBadgeStrip
                                placement="episode"
                                compact
                                maxCount={4}
                                specTags={ep.spec_tags}
                                streams={ep.primary_file_id ? detail.streams_by_file[ep.primary_file_id] : undefined}
                                probeStatus={ep.probe_status}
                                fallback={
                                  ep.spec_tags.resolution ? <span>· {ep.spec_tags.resolution}</span> : null
                                }
                              />
                            </div>
                          </div>
                        </div>
                      )
                    })}
                  </div>
                )}
              </section>
            )}

            <SeriesShelf itemId={itemId} collection={detail.item.metadata_json?.collection} />

            {/* Cast Gallery */}
            {detail.cast.length > 0 ? (
              <section className="mrd-surface space-y-4 rounded-[24px] p-5 sm:p-6">
                <h2 className="text-base font-semibold tracking-tight">演职员阵容</h2>
                <div className="grid grid-cols-2 gap-3 sm:grid-cols-4 md:grid-cols-5 lg:grid-cols-6 xl:grid-cols-8">
                  {detail.cast.slice(0, 16).map((member, idx) => {
                    const avatarUrl = mediaImageUrl(member.avatar_sha256, 160)
                    return (
                      <div key={`${member.name}-${idx}`} className="text-center">
                        <div
                          className="mx-auto aspect-square w-20 overflow-hidden rounded-full border shadow-sm"
                          style={{
                            backgroundColor: 'var(--mrd-bg-subtle)',
                            borderColor: 'var(--mrd-border-subtle)',
                          }}
                        >
                          {avatarUrl ? (
                            <img
                              src={avatarUrl}
                              alt={member.name}
                              loading="lazy"
                              className="h-full w-full object-cover"
                            />
                          ) : (
                            <div
                              className="flex h-full w-full items-center justify-center text-lg font-semibold"
                              style={{ color: 'var(--mrd-text-secondary)' }}
                            >
                              {member.name.slice(0, 1)}
                            </div>
                          )}
                        </div>
                        <p className="mt-2 truncate text-xs font-medium">{member.name}</p>
                        {member.character ? (
                          <p className="truncate text-[10px]" style={{ color: 'var(--mrd-text-tertiary)' }}>
                            饰 {member.character}
                          </p>
                        ) : null}
                      </div>
                    )
                  })}
                </div>
              </section>
            ) : null}

            {/* File Delivery & Audio/Video Streams Info Card */}
            {selectedFile ? (
              <section className="mrd-surface space-y-3 rounded-[24px] p-5 sm:p-6">
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <div>
                    <h2 className="text-base font-semibold tracking-tight">媒体文件与音视频轨详情</h2>
                    <p className="mt-0.5 text-xs" style={{ color: 'var(--mrd-text-tertiary)' }}>
                      {selectedFile.local_or_strm_path}
                    </p>
                    <MediaBadgeStrip
                      placement="hero"
                      compact
                      specTags={selectedFile.spec_tags}
                      streams={selectedStreams}
                      probeStatus={selectedFile.probe_status}
                      className="mt-2"
                    />
                  </div>
                  <div className="flex flex-wrap gap-1.5 text-[11px]">
                    <span
                      className="rounded-full px-2.5 py-0.5 font-medium"
                      style={{ backgroundColor: 'var(--mrd-success-soft)', color: 'var(--mrd-success)' }}
                    >
                      {selectedFile.local_or_strm_path.startsWith('115://')
                        ? '云端直连'
                        : '本地文件'}
                    </span>
                    <span
                      className="rounded-full px-2.5 py-0.5 font-medium"
                      style={{ backgroundColor: 'var(--mrd-bg-subtle)', color: 'var(--mrd-text-secondary)' }}
                    >
                      {formatBytes(selectedFile.size_bytes)} · 洗版分 {selectedFile.washing_score}
                    </span>
                    {selectedFile.duration_ms ? (
                      <span
                        className="rounded-full px-2.5 py-0.5 font-medium"
                        style={{ backgroundColor: 'var(--mrd-bg-subtle)', color: 'var(--mrd-text-secondary)' }}
                      >
                        精确时长 {formatDurationMs(selectedFile.duration_ms)}
                      </span>
                    ) : null}
                    {isAdmin ? (
                      <button
                        type="button"
                        disabled={lockMutation.isPending}
                        onClick={() =>
                          lockMutation.mutate({ id: selectedFile.id, locked: !selectedFile.manual_locked })
                        }
                        title={selectedFile.manual_locked ? '已锁定，洗版不会替换' : '锁定后，洗版不会替换'}
                        className="cursor-pointer rounded-full px-2.5 py-0.5 font-medium disabled:opacity-50"
                        style={
                          selectedFile.manual_locked
                            ? { backgroundColor: 'var(--mrd-success-soft)', color: 'var(--mrd-success)' }
                            : { backgroundColor: 'var(--mrd-accent-soft)', color: 'var(--mrd-accent)' }
                        }
                      >
                        {selectedFile.manual_locked ? '版本已锁定' : '锁定版本'}
                      </button>
                    ) : null}
                    {isAdmin ? (
                      <Button
                        variant="tonal"
                        size="sm"
                        disabled={probeMutation.isPending}
                        onClick={() => probeMutation.mutate(selectedFile.id)}
                      >
                        {probeMutation.isPending ? '探测中…' : '探测音视频轨'}
                      </Button>
                    ) : null}
                  </div>
                </div>

                {probeMutation.isError ? (
                  <p className="text-xs" style={{ color: 'var(--mrd-danger)' }}>
                    {probeMutation.error instanceof ApiClientError
                      ? probeMutation.error.message
                      : '探测失败，请检查 ffprobe 环境或源路径。'}
                  </p>
                ) : null}

                {selectedStreams.length > 0 ? (
                  <div className="grid gap-2 sm:grid-cols-2 lg:grid-cols-3">
                    {selectedStreams.map((s) => (
                      <div
                        key={s.id}
                        className="rounded-xl border px-3 py-2 text-xs"
                        style={{
                          backgroundColor: 'var(--mrd-bg-subtle)',
                          borderColor: 'var(--mrd-border-subtle)',
                        }}
                      >
                        <p className="font-semibold">
                          #{s.stream_index} · {s.stream_type.toUpperCase()} · {s.codec_name.toUpperCase()}
                        </p>
                        <p className="mt-0.5 text-[11px]" style={{ color: 'var(--mrd-text-secondary)' }}>
                          {[
                            s.width && s.height ? `${s.width}×${s.height}` : null,
                            s.dynamic_range,
                            s.channels ? `${s.channels} 声道` : null,
                            s.language,
                            s.title,
                          ]
                            .filter(Boolean)
                            .join(' · ') || '标准媒体流'}
                        </p>
                      </div>
                    ))}
                  </div>
                ) : (
                  <p className="text-xs" style={{ color: 'var(--mrd-text-secondary)' }}>
                    当前规格摘要：
                    {[
                      selectedFile.spec_tags.resolution,
                      selectedFile.spec_tags.source,
                      selectedFile.spec_tags.dynamic_range,
                      selectedFile.spec_tags.video_codec,
                      selectedFile.spec_tags.audio_codec,
                      selectedFile.spec_tags.subtitle_tag,
                    ]
                      .filter(Boolean)
                      .join(' · ') || '尚未探测详细音视频轨'}
                  </p>
                )}
              </section>
            ) : null}
          </div>
        )}
      </main>

      {detail ? (
        <SkipRulesModal
          open={skipRulesOpen}
          itemId={itemId}
          seasonNumbers={detail.seasons.map((s) => s.season_number)}
          onClose={() => setSkipRulesOpen(false)}
        />
      ) : null}

      <CinemaPlayerOverlay
        target={activePlayback}
        onClose={() => setActivePlayback(null)}
        onProgressSynced={refreshDetail}
      />
    </div>
  )
}
