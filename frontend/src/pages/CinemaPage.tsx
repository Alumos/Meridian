import { useEffect, useMemo, useRef, useState } from 'react'
import { useInfiniteQuery, useQuery, useQueryClient } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import { AnimatePresence, motion } from 'motion/react'
import { Button } from '../components/Button'
import { CinemaNavBar, type CinemaCategoryFilter } from '../components/CinemaNavBar'
import { CinemaPlayerOverlay, type ActivePlaybackTarget } from '../components/CinemaPlayerOverlay'
import { CollectionGrid } from '../components/CollectionGrid'
import { GlassSelect } from '../components/GlassSelect'
import {
  cardPlaybackTarget,
  EmptyCinemaState,
  POSTER_GRID,
  POSTER_SHELF,
  PosterCard,
  TitleArtwork,
  WideCard,
  continueWatchingCard,
} from '../components/MediaCards'
import { MediaBadgeStrip } from '../components/MediaBadges'
import { DriftRail } from '../components/PosterRail'
import { ThumbHashImage } from '../components/ThumbHashImage'
import {
  ChevronLeftIcon,
  ChevronRightIcon,
  InfoIcon,
  PlayIcon,
  StarIcon,
} from '../components/Icons'
import {
  fetchCinemaHome,
  fetchCinemaItems,
  formatDurationMs,
  formatPlaybackClock,
  mediaImageUrl,
  type CinemaItemCard,
  type SessionUserInfo,
} from '../lib/api'

import { mediaKindLabel } from '../lib/format'
import { useInfiniteScrollSentinel } from '../lib/hooks'

type CinemaSort = 'updated' | 'rating' | 'year' | 'title'

const FILTERED_PAGE = 60
// The select shows its placeholder for an empty value.
const ALL_LIBRARIES = 'all'

export function CinemaPage({ user }: { user: SessionUserInfo }) {
  const queryClient = useQueryClient()
  const [category, setCategory] = useState<CinemaCategoryFilter>('all')
  const [libraryFilter, setLibraryFilter] = useState<string>('')
  const [searchQuery, setSearchQuery] = useState('')
  const [sort, setSort] = useState<CinemaSort>('updated')
  const [heroIndex, setHeroIndex] = useState(0)
  const [activePlayback, setActivePlayback] = useState<ActivePlaybackTarget | null>(null)

  const homeQuery = useQuery({
    queryKey: ['cinema', 'home'],
    queryFn: fetchCinemaHome,
  })

  const [debouncedQuery, setDebouncedQuery] = useState('')
  useEffect(() => {
    const q = searchQuery.trim()
    if (!q) {
      setDebouncedQuery('')
      return
    }
    const timer = window.setTimeout(() => setDebouncedQuery(q), 300)
    return () => window.clearTimeout(timer)
  }, [searchQuery])

  const isFiltered = category !== 'all' || libraryFilter !== '' || debouncedQuery.length > 0

  const filteredQuery = useInfiniteQuery({
    queryKey: ['cinema', 'items', category, libraryFilter, debouncedQuery, sort],
    queryFn: ({ pageParam }) =>
      fetchCinemaItems({
        media_kind: category === 'all' ? undefined : category,
        library_id: libraryFilter || undefined,
        q: debouncedQuery || undefined,
        sort,
        offset: pageParam,
        limit: FILTERED_PAGE,
      }),
    initialPageParam: 0,
    getNextPageParam: (last, pages) => {
      const loaded = pages.reduce((n, p) => n + p.items.length, 0)
      return last.items.length > 0 && loaded < last.total ? loaded : undefined
    },
    enabled: isFiltered && category !== 'collection',
  })
  const filteredItems = filteredQuery.data?.pages.flatMap((p) => p.items) ?? []
  const filteredTotal = filteredQuery.data?.pages[0]?.total ?? 0
  const moreRef = useInfiniteScrollSentinel(filteredQuery)

  const home = homeQuery.data
  const heroList = home?.hero_items ?? []

  const refreshCinema = () => {
    void queryClient.invalidateQueries({ queryKey: ['cinema'] })
  }

  const playFromCard = (card: CinemaItemCard) => {
    const target = cardPlaybackTarget(card)
    if (target) setActivePlayback(target)
  }

  const libraryOptions = useMemo(() => {
    const libs = home?.libraries ?? []
    return [
      { value: ALL_LIBRARIES, label: '全部媒体库' },
      ...libs.map((l) => ({ value: l.library_id, label: `${l.name} (${l.total_items})` })),
    ]
  }, [home?.libraries])

  const sortOptions = [
    { value: 'updated', label: '最近更新' },
    { value: 'rating', label: '评分最高' },
    { value: 'year', label: '年份最新' },
    { value: 'title', label: '片名 A–Z' },
  ]

  return (
    <div className="relative min-h-screen pb-16">
      <div className="mrd-ambient-bg" />

      <CinemaNavBar
        user={user}
        activeCategory={category}
        onSelectCategory={(cat) => {
          setCategory(cat)
          if (cat !== 'all') setLibraryFilter('')
          window.scrollTo({ top: 0 })
        }}
        searchQuery={searchQuery}
        onSearchChange={setSearchQuery}
      />

      <main className="mx-auto mt-4 max-w-[1440px] px-4 sm:px-8">
        {homeQuery.isLoading ? (
          <div className="mrd-surface flex min-h-[55vh] items-center justify-center rounded-[28px] p-10 text-sm" style={{ color: 'var(--mrd-text-secondary)' }}>
            正在载入影院片库…
          </div>
        ) : home && home.stats.total_items === 0 ? (
          <EmptyCinemaState />
        ) : category === 'collection' ? (
          <CollectionGrid query={debouncedQuery} />
        ) : isFiltered ? (
          <section className="space-y-5">
            <div className="mrd-surface flex flex-wrap items-center justify-between gap-3 rounded-[22px] px-4 py-3.5 sm:px-5">
              <div className="min-w-0 flex-1">
                <h1 className="truncate text-base font-semibold tracking-tight">
                  {debouncedQuery
                    ? `搜索「${debouncedQuery}」`
                    : category === 'all'
                      ? '按媒体库筛选'
                      : `${mediaKindLabel(category, category)}片库`}
                </h1>
                <p className="text-xs" style={{ color: 'var(--mrd-text-tertiary)' }}>
                  共找到 {filteredTotal} 部匹配作品
                </p>
              </div>
              <div className="order-last grid w-full grid-cols-2 gap-2.5 sm:order-none sm:flex sm:w-auto">
                <div className="min-w-0 sm:w-44">
                  <GlassSelect
                    value={libraryFilter || ALL_LIBRARIES}
                    onChange={(v) => setLibraryFilter(v === ALL_LIBRARIES ? '' : v)}
                    options={libraryOptions}
                  />
                </div>
                <div className="min-w-0 sm:w-36">
                  <GlassSelect
                    value={sort}
                    onChange={(v) => setSort(v as CinemaSort)}
                    options={sortOptions}
                  />
                </div>
              </div>
              <Button
                onClick={() => {
                  setCategory('all')
                  setLibraryFilter('')
                  setSearchQuery('')
                }}
              >
                返回影院首页
              </Button>
            </div>

            {filteredQuery.isLoading ? (
              <div className="mrd-surface rounded-[24px] p-12 text-center text-xs" style={{ color: 'var(--mrd-text-secondary)' }}>
                正在检索片库…
              </div>
            ) : filteredItems.length === 0 ? (
              <div className="mrd-surface rounded-[24px] p-12 text-center text-sm" style={{ color: 'var(--mrd-text-secondary)' }}>
                没有找到符合条件的影视条目，试试换个关键词或拼音首字母。
              </div>
            ) : (
              <div className={POSTER_GRID}>
                {filteredItems.map((card) => (
                  <PosterCard key={card.id} card={card} onQuickPlay={playFromCard} />
                ))}
              </div>
            )}
            {filteredQuery.hasNextPage && <div ref={moreRef} className="h-px" />}
          </section>
        ) : (
          <div className="space-y-8 sm:space-y-10">
            {/* Immersive Hero Showcase */}
            {heroList.length > 0 ? (
              <CinemaHeroShowcase
                items={heroList}
                activeIndex={heroIndex % heroList.length}
                onSelectSlide={setHeroIndex}
                onPlay={playFromCard}
                paused={activePlayback !== null}
              />
            ) : null}

            {/* Single-Row Continue Watching Rail */}
            {home && home.continue_watching.length > 0 ? (
              <section className="space-y-2">
                <h2 className="text-lg font-semibold tracking-tight">继续观看</h2>
                <DriftRail
                  items={home.continue_watching}
                  itemKey={(cw) => cw.media_file_id}
                  itemClassName="w-[clamp(14.5rem,68vw,18.5rem)] shrink-0 pr-3 sm:pr-4"
                  bleedClassName="-mx-4 sm:-mx-8"
                  padClassName="px-4 sm:px-8"
                  renderItem={(cw, copy) => {
                    const card = continueWatchingCard(cw)
                    return (
                      <WideCard
                        {...card}
                        loading="eager"
                        tabIndex={copy ? -1 : undefined}
                        onPlay={() =>
                          setActivePlayback({ fileId: cw.media_file_id, title: cw.title, subtitle: card.subtitle })
                        }
                      />
                    )
                  }}
                />
              </section>
            ) : null}

            {home && home.favorites.length > 0 ? (
              <section className="space-y-3.5">
                <h2 className="text-lg font-semibold tracking-tight">我的收藏</h2>
                <div className={POSTER_SHELF}>
                  {home.favorites.map((card) => (
                    <PosterCard key={card.id} card={card} onQuickPlay={playFromCard} />
                  ))}
                </div>
              </section>
            ) : null}

            {/* Recently Added Shelf */}
            {home && home.recently_added.length > 0 ? (
              <section className="space-y-3.5">
                <div className="flex items-center justify-between">
                  <div>
                    <h2 className="text-lg font-semibold tracking-tight">最近入库</h2>
                    <p className="text-xs" style={{ color: 'var(--mrd-text-tertiary)' }}>
                      共 {home.stats.total_items} 部作品 · 电影 {home.stats.movies} · 剧集 {home.stats.series} · 动画 {home.stats.anime}
                    </p>
                  </div>
                </div>
                <div className={POSTER_SHELF}>
                  {home.recently_added.map((card) => (
                    <PosterCard key={card.id} card={card} onQuickPlay={playFromCard} />
                  ))}
                </div>
              </section>
            ) : null}

            {/* Per-Library Curated Shelves */}
            {home?.libraries.map((shelf) => (
              <section key={shelf.library_id} className="space-y-3.5">
                <div className="flex items-center justify-between">
                  <div className="flex items-baseline gap-2.5">
                    <h2 className="text-lg font-semibold tracking-tight">{shelf.name}</h2>
                    <span className="text-xs" style={{ color: 'var(--mrd-text-tertiary)' }}>
                      {shelf.total_items} 部
                    </span>
                  </div>
                  <button
                    type="button"
                    onClick={() => {
                      setLibraryFilter(shelf.library_id)
                      window.scrollTo({ top: 0 })
                    }}
                    className="cursor-pointer text-xs font-medium hover:underline"
                    style={{ color: 'var(--mrd-accent)' }}
                  >
                    查看全部 →
                  </button>
                </div>
                <div className={POSTER_SHELF}>
                  {shelf.items.map((card) => (
                    <PosterCard key={card.id} card={card} onQuickPlay={playFromCard} />
                  ))}
                </div>
              </section>
            ))}
          </div>
        )}
      </main>

      <CinemaPlayerOverlay
        target={activePlayback}
        onClose={() => setActivePlayback(null)}
        onProgressSynced={refreshCinema}
      />
    </div>
  )
}

const HERO_AUTO_ADVANCE_MS = 6500

function CinemaHeroShowcase({
  items,
  activeIndex,
  onSelectSlide,
  onPlay,
  paused,
}: {
  items: CinemaItemCard[]
  activeIndex: number
  onSelectSlide: (idx: number) => void
  onPlay: (item: CinemaItemCard) => void
  paused: boolean
}) {
  const totalSlides = items.length
  const item = items[activeIndex]
  const [hovered, setHovered] = useState(false)
  const [focused, setFocused] = useState(false)
  const [hidden, setHidden] = useState(false)
  const [reducedMotion, setReducedMotion] = useState(false)
  const touchStart = useRef<{ x: number; y: number } | null>(null)

  useEffect(() => {
    const media = window.matchMedia('(prefers-reduced-motion: reduce)')
    const syncMotion = () => setReducedMotion(media.matches)
    const syncVis = () => setHidden(document.hidden)
    syncMotion()
    syncVis()
    media.addEventListener('change', syncMotion)
    document.addEventListener('visibilitychange', syncVis)
    return () => {
      media.removeEventListener('change', syncMotion)
      document.removeEventListener('visibilitychange', syncVis)
    }
  }, [])

  const goRelative = (delta: number) => {
    if (totalSlides <= 1) return
    onSelectSlide((activeIndex + delta + totalSlides) % totalSlides)
  }

  useEffect(() => {
    if (totalSlides <= 1 || paused || hovered || focused || hidden || reducedMotion) return
    const timer = window.setInterval(() => {
      onSelectSlide((activeIndex + 1) % totalSlides)
    }, HERO_AUTO_ADVANCE_MS)
    return () => window.clearInterval(timer)
  }, [activeIndex, totalSlides, paused, hovered, focused, hidden, reducedMotion, onSelectSlide])

  const backdropUrl = mediaImageUrl(item.backdrop_path ?? item.poster_path, 720)
  const originalBackdropUrl = mediaImageUrl(item.backdrop_path ?? item.poster_path)
  const genres = item.metadata_json?.genres ?? []
  const playableId = item.resume_file_id ?? item.primary_file_id
  const hasResume = item.resume_position_ms >= 5000 && !item.is_played
  const slideDuration = reducedMotion ? 0 : 0.4

  return (
    <section
      aria-roledescription="carousel"
      aria-label="焦点推荐"
      tabIndex={totalSlides > 1 ? 0 : undefined}
      onMouseEnter={() => setHovered(true)}
      onMouseLeave={() => setHovered(false)}
      onFocusCapture={() => setFocused(true)}
      onBlurCapture={(e) => {
        if (!e.currentTarget.contains(e.relatedTarget as Node | null)) setFocused(false)
      }}
      onKeyDown={(e) => {
        if (e.key === 'ArrowLeft') {
          e.preventDefault()
          goRelative(-1)
        } else if (e.key === 'ArrowRight') {
          e.preventDefault()
          goRelative(1)
        }
      }}
      onTouchStart={(e) => {
        const touch = e.touches[0]
        if (touch) touchStart.current = { x: touch.clientX, y: touch.clientY }
      }}
      onTouchEnd={(e) => {
        const start = touchStart.current
        const touch = e.changedTouches[0]
        touchStart.current = null
        if (!start || !touch || totalSlides <= 1) return
        const dx = touch.clientX - start.x
        const dy = touch.clientY - start.y
        if (Math.abs(dx) >= 45 && Math.abs(dx) > Math.abs(dy) * 1.2) {
          goRelative(dx < 0 ? 1 : -1)
        }
      }}
      // One height on a phone, or the page below jumps with every slide.
      className="group relative h-[440px] overflow-hidden rounded-[28px] border shadow-2xl focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-[var(--mrd-accent)] sm:h-auto sm:min-h-[420px]"
      style={{ borderColor: 'var(--mrd-border-subtle)' }}
    >
      {/* Crossfading Full-Bleed Backdrop Layer */}
      <AnimatePresence mode="sync">
        <motion.div
          key={item.id}
          initial={{ opacity: 0 }}
          animate={{ opacity: 1 }}
          exit={{ opacity: 0 }}
          transition={{ duration: slideDuration, ease: 'easeOut' }}
          className="absolute inset-0"
        >
          {originalBackdropUrl || backdropUrl ? (
            <ThumbHashImage
              src={(originalBackdropUrl ?? backdropUrl) as string}
              alt={item.title}
              thumbhash={item.backdrop_path ? item.backdrop_thumbhash : item.poster_thumbhash}
              loading="eager"
              wrapperClassName="absolute inset-0 block h-full w-full"
              className="h-full w-full object-cover object-center"
            />
          ) : (
            <div
              className="absolute inset-0"
              style={{
                background:
                  'linear-gradient(135deg, rgba(16,32,68,0.95) 0%, rgba(12,18,32,0.98) 60%, rgba(30,22,56,0.95) 100%)',
              }}
            />
          )}
        </motion.div>
      </AnimatePresence>

      {/* Atmospheric Multi-Stop Gradient Scrim for Crisp Typography */}
      <div
        className="pointer-events-none absolute inset-0"
        style={{
          background:
            'linear-gradient(90deg, rgba(6,9,16,0.92) 0%, rgba(6,9,16,0.68) 48%, rgba(6,9,16,0.22) 100%)',
        }}
      />
      <div
        className="pointer-events-none absolute inset-0"
        style={{
          background:
            'linear-gradient(180deg, rgba(6,9,16,0.12) 0%, rgba(6,9,16,0.08) 45%, rgba(6,9,16,0.94) 100%)',
        }}
      />

      {/* Content Overlay */}
      <AnimatePresence mode="wait">
        <motion.div
          key={item.id}
          initial={reducedMotion ? false : { opacity: 0, y: 10 }}
          animate={{ opacity: 1, y: 0 }}
          exit={reducedMotion ? undefined : { opacity: 0, y: -6 }}
          transition={{ duration: reducedMotion ? 0 : 0.28, ease: 'easeOut' }}
          className="relative z-10 flex h-full flex-col justify-end p-5 pb-12 text-white sm:min-h-[420px] sm:px-16 sm:py-10 lg:max-w-3xl"
        >
          <div className="flex flex-wrap items-center gap-2 text-xs font-medium">
            <span className="rounded-full bg-white/15 px-2.5 py-0.5 backdrop-blur-md">
              {item.library_name}
            </span>
            {item.rating_tmdb ? (
              <span className="inline-flex items-center gap-1 rounded-full bg-amber-400/20 px-2.5 py-0.5 text-amber-200 backdrop-blur-md">
                <StarIcon size={12} />
                {item.rating_tmdb.toFixed(1)}
              </span>
            ) : null}
            {item.release_year ? (
              <span className="rounded-full bg-white/10 px-2.5 py-0.5 text-white/85">
                {item.release_year}
              </span>
            ) : null}
            <MediaBadgeStrip
              placement="hero"
              specTags={item.best_spec_tags}
              probeStatus={item.probe_status}
              fallback={
                <>
                  {item.best_spec_tags.resolution ? (
                    <span className="rounded-full bg-sky-400/20 px-2.5 py-0.5 text-sky-200">
                      {item.best_spec_tags.resolution}
                    </span>
                  ) : null}
                  {item.best_spec_tags.dynamic_range ? (
                    <span className="rounded-full bg-purple-400/20 px-2.5 py-0.5 text-purple-200">
                      {item.best_spec_tags.dynamic_range}
                    </span>
                  ) : null}
                  {item.best_spec_tags.video_codec ? (
                    <span className="rounded-full bg-white/10 px-2.5 py-0.5 text-white/80">
                      {item.best_spec_tags.video_codec}
                    </span>
                  ) : null}
                </>
              }
            />
          </div>

          <TitleArtwork
            logoSha={item.metadata_json?.logo_sha}
            title={item.title}
            headingClassName="mt-3 line-clamp-2 text-[1.75rem] font-bold leading-tight tracking-tight sm:text-4xl lg:text-5xl"
            imgClassName="mt-3 max-h-20 w-auto self-start max-w-[min(82%,24rem)] object-contain object-left drop-shadow-[0_4px_20px_rgba(0,0,0,0.7)] sm:max-h-28 sm:max-w-[26rem] lg:max-h-32"
          />
          {item.original_title && item.original_title !== item.title ? (
            <p className="mt-1 truncate text-sm text-white/70">{item.original_title}</p>
          ) : null}

          {genres.length > 0 ? (
            <div className="mt-2.5 flex max-h-6 flex-wrap gap-1.5 overflow-hidden sm:max-h-none">
              {genres.map((g) => (
                <span
                  key={g}
                  className="rounded-lg border border-white/15 bg-white/5 px-2 py-0.5 text-[11px] text-white/80"
                >
                  {g}
                </span>
              ))}
            </div>
          ) : null}

          {item.overview ? (
            <p className="mt-3 line-clamp-2 max-w-2xl sm:line-clamp-3 text-xs leading-relaxed text-white/80 sm:text-sm">
              {item.overview}
            </p>
          ) : null}

          <div className="mt-4 flex flex-wrap items-center gap-2.5 sm:mt-6 sm:gap-3">
            {playableId ? (
              <button
                type="button"
                onClick={() => onPlay(item)}
                className="flex cursor-pointer items-center gap-2 rounded-2xl bg-white px-5 py-2.5 text-sm font-semibold text-slate-950 shadow-lg transition-transform hover:scale-[1.02] active:scale-[0.98]"
              >
                <PlayIcon size={17} />
                <span>
                  {hasResume
                    ? `继续观看 · ${formatPlaybackClock(item.resume_position_ms)}`
                    : '立即播放'}
                </span>
              </button>
            ) : null}

            <Link
              to="/cinema/item/$itemId"
              params={{ itemId: item.id }}
              className="flex items-center gap-2 rounded-2xl border border-white/25 bg-white/12 px-5 py-2.5 text-sm font-medium text-white backdrop-blur-md transition-colors hover:bg-white/20"
            >
              <InfoIcon size={16} />
              <span>
                详情<span className="hidden sm:inline">与媒体流</span>
              </span>
            </Link>

            {item.primary_duration_ms ? (
              <span className="hidden text-xs text-white/65 sm:inline">
                片长 {formatDurationMs(item.primary_duration_ms)}
              </span>
            ) : null}
          </div>
        </motion.div>
      </AnimatePresence>

      {totalSlides > 1 ? (
        <>
          <button
            type="button"
            onClick={() => goRelative(-1)}
            aria-label="上一张焦点推荐"
            className="absolute left-4 top-1/2 z-20 hidden h-10 w-10 -translate-y-1/2 cursor-pointer items-center justify-center rounded-full border border-white/20 bg-black/35 text-white opacity-70 backdrop-blur-md transition-all hover:scale-105 hover:bg-black/55 hover:opacity-100 group-hover:opacity-95 sm:flex"
          >
            <ChevronLeftIcon size={18} />
          </button>
          <button
            type="button"
            onClick={() => goRelative(1)}
            aria-label="下一张焦点推荐"
            className="absolute right-4 top-1/2 z-20 hidden h-10 w-10 -translate-y-1/2 cursor-pointer items-center justify-center rounded-full border border-white/20 bg-black/35 text-white opacity-70 backdrop-blur-md transition-all hover:scale-105 hover:bg-black/55 hover:opacity-100 group-hover:opacity-95 sm:flex"
          >
            <ChevronRightIcon size={18} />
          </button>

          <div className="absolute inset-x-0 bottom-2.5 z-20 flex justify-center sm:bottom-5 sm:left-auto sm:right-6">
            {Array.from({ length: totalSlides }).map((_, idx) => (
              <button
                key={idx}
                type="button"
                onClick={() => onSelectSlide(idx)}
                className="cursor-pointer px-1 py-2"
                aria-label={`切换到第 ${idx + 1} 张焦点推荐`}
                aria-current={idx === activeIndex ? 'true' : undefined}
              >
                <span
                  className="block h-2 rounded-full transition-all"
                  style={{
                    width: idx === activeIndex ? '24px' : '8px',
                    backgroundColor: idx === activeIndex ? '#ffffff' : 'rgba(255,255,255,0.4)',
                  }}
                />
              </button>
            ))}
          </div>
        </>
      ) : null}
    </section>
  )
}
