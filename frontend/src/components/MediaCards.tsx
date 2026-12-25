import { useState } from 'react'
import { Link } from '@tanstack/react-router'
import { LinkButton } from './Button'
import { CheckCircleIcon, ClapperboardIcon, PlayIcon, StarIcon } from './Icons'
import { MediaBadgeStrip } from './MediaBadges'
import { ThumbHashImage } from './ThumbHashImage'
import { openPoster } from '../lib/posterTransition'
import { formatPlaybackClock, mediaImageUrl, type CinemaItemCard, type ContinueWatchingItem } from '../lib/api'

// Columns follow the container (capped by the 1440px main), not the viewport.
const POSTER_COLUMNS =
  'sm:grid-cols-[repeat(auto-fill,minmax(9.5rem,1fr))] sm:gap-4 lg:grid-cols-[repeat(auto-fill,minmax(10.5rem,1fr))]'

export const POSTER_GRID = `grid grid-cols-3 gap-x-2.5 gap-y-4 ${POSTER_COLUMNS}`

/** The same grid for a handful of cards; on a phone it is one row to swipe through. */
export const POSTER_SHELF = `sm:grid ${POSTER_COLUMNS} max-sm:-mx-4 max-sm:flex max-sm:snap-x max-sm:scroll-px-4 max-sm:gap-2.5 max-sm:overflow-x-auto max-sm:overscroll-x-contain max-sm:px-4 max-sm:pb-1 max-sm:[scrollbar-width:none] max-sm:*:w-[7.25rem] max-sm:*:shrink-0 max-sm:*:snap-start`

/** Renders a work's transparent ClearLogo when available, falling back cleanly to text. */
export function TitleArtwork({
  logoSha,
  title,
  headingClassName,
  imgClassName,
}: {
  logoSha?: string | null
  title: string
  headingClassName: string
  imgClassName: string
}) {
  const [failedSha, setFailedSha] = useState<string | null>(null)
  const logoUrl = mediaImageUrl(logoSha)
  if (logoUrl && failedSha !== logoSha) {
    return (
      <>
        <h1 className="sr-only">{title}</h1>
        <img
          src={logoUrl}
          alt={title}
          className={imgClassName}
          onError={() => setFailedSha(logoSha ?? null)}
        />
      </>
    )
  }
  return <h1 className={headingClassName}>{title}</h1>
}

export function cardPlaybackTarget(card: CinemaItemCard) {
  const fileId = card.resume_file_id ?? card.primary_file_id
  if (!fileId) return null
  return {
    fileId,
    title: card.title,
    subtitle: card.release_year ? `${card.release_year} · ${card.library_name}` : card.library_name,
  }
}

export function PosterCard({
  card,
  onQuickPlay,
  loading = 'lazy',
  tabIndex,
}: {
  card: CinemaItemCard
  loading?: 'lazy' | 'eager'
  tabIndex?: number
  /** Adds the play button; without it the card only opens the detail page. */
  onQuickPlay?: (card: CinemaItemCard) => void
}) {
  const posterUrl = mediaImageUrl(card.poster_path, 360)
  const playableId = card.resume_file_id ?? card.primary_file_id
  const pct =
    card.resume_duration_ms > 0 && card.resume_position_ms > 0 && !card.is_played
      ? Math.min(100, Math.round((card.resume_position_ms / card.resume_duration_ms) * 100))
      : 0

  return (
    <article className="group flex min-w-0 flex-col">
      <div
        className="relative aspect-[2/3] w-full overflow-hidden rounded-[16px] border shadow-sm transition-all duration-200 sm:rounded-[20px] group-hover:-translate-y-1 group-hover:shadow-xl"
        style={{
          backgroundColor: 'var(--mrd-bg-subtle)',
          borderColor: 'var(--mrd-border-subtle)',
        }}
      >
        <Link
          to="/cinema/item/$itemId"
          params={{ itemId: card.id }}
          tabIndex={tabIndex}
          onClick={(e) => {
            if (posterUrl) {
              openPoster(e.currentTarget, {
                id: card.id,
                title: card.title,
                src: posterUrl,
                thumbhash: card.poster_thumbhash,
              })
            }
          }}
          className="block h-full w-full overflow-hidden rounded-[15px] sm:rounded-[19px]"
        >
          {posterUrl ? (
            <ThumbHashImage
              src={posterUrl}
              alt={card.title}
              thumbhash={card.poster_thumbhash}
              loading={loading}
              className="h-full w-full object-cover group-hover:scale-105"
            />
          ) : (
            <div className="flex h-full w-full flex-col items-center justify-center p-4 text-center">
              <ClapperboardIcon size={28} style={{ color: 'var(--mrd-text-tertiary)' }} />
              <p className="mt-2 line-clamp-2 text-xs font-medium">{card.title}</p>
            </div>
          )}
        </Link>

        {/* Top-Right Rating Pill */}
        {card.rating_tmdb ? (
          <span className="pointer-events-none absolute right-2 top-2 inline-flex items-center gap-0.5 rounded-full bg-black/65 px-2 py-0.5 text-[10px] font-semibold text-amber-300 backdrop-blur-md">
            <StarIcon size={10} />
            {card.rating_tmdb.toFixed(1)}
          </span>
        ) : null}

        {/* Top-Left Watched Indicator */}
        {card.is_played ? (
          <span className="pointer-events-none absolute left-2 top-2 rounded-full bg-emerald-500/85 p-1 text-white shadow">
            <CheckCircleIcon size={12} />
          </span>
        ) : null}

        {/* Quick Hover Play Button; without a hover it would be an unseen spot that plays. */}
        {playableId && onQuickPlay ? (
          <button
            type="button"
            onClick={(e) => {
              e.preventDefault()
              onQuickPlay(card)
            }}
            className="absolute bottom-3 right-2.5 flex h-9 w-9 cursor-pointer items-center justify-center rounded-full bg-white/95 text-slate-900 opacity-0 shadow-lg transition-all duration-200 hover:scale-105 group-hover:opacity-100 [@media(hover:none)]:hidden"
            aria-label={`播放 ${card.title}`}
            title="立即播放"
          >
            <PlayIcon size={15} />
          </button>
        ) : null}

        {/* Bottom-Left Resolution / Nuvio Spec Badges */}
        <div className="pointer-events-none absolute bottom-2.5 left-2 max-w-[calc(100%-1rem)] sm:max-w-[calc(100%-3.25rem)]">
          <MediaBadgeStrip
            placement="card"
            compact
            maxCount={2}
            specTags={card.best_spec_tags}
            probeStatus={card.probe_status}
            fallback={
              card.best_spec_tags.resolution ? (
                <span className="rounded-md bg-black/65 px-1.5 py-0.5 text-[10px] font-medium text-white backdrop-blur-md">
                  {card.best_spec_tags.resolution}
                </span>
              ) : null
            }
          />
        </div>

        {/* Bottom Resume Progress Strip */}
        {pct > 0 ? (
          <div className="pointer-events-none absolute bottom-0 left-0 right-0 h-1 bg-black/40">
            <div
              className="h-full"
              style={{ width: `${pct}%`, backgroundColor: 'var(--mrd-accent)' }}
            />
          </div>
        ) : null}
      </div>

      <Link to="/cinema/item/$itemId" params={{ itemId: card.id }} tabIndex={tabIndex} className="mt-2 px-0.5">
        <p className="truncate text-[13px] font-semibold tracking-tight sm:text-sm group-hover:text-[var(--mrd-accent)]">
          {card.title}
        </p>
        <p className="truncate text-[11px]" style={{ color: 'var(--mrd-text-tertiary)' }}>
          {card.release_year ? `${card.release_year} · ` : ''}
          {card.media_kind === 'movie'
            ? card.library_name
            : `${card.episode_count_indexed} 集`}
        </p>
      </Link>
    </article>
  )
}

/** Landscape card for an episode or a half-watched title; plays on click, or opens the detail page. */
export function WideCard({
  itemId,
  image,
  thumbhash,
  title,
  subtitle,
  percent,
  loading = 'lazy',
  tabIndex,
  onPlay,
}: {
  itemId: string
  image: string | null
  thumbhash?: string
  title: string
  subtitle: string
  /** Watched share; leave out for something not started. */
  percent?: number
  loading?: 'lazy' | 'eager'
  tabIndex?: number
  onPlay?: () => void
}) {
  const className =
    'mrd-surface group relative block aspect-video w-full cursor-pointer overflow-hidden rounded-[20px] bg-slate-900 text-left transition-transform duration-200 hover:-translate-y-1'
  const body = (
    <>
      {image ? (
        <ThumbHashImage
          src={mediaImageUrl(image, 720) ?? ''}
          alt={title}
          thumbhash={thumbhash}
          loading={loading}
          className="h-full w-full object-cover group-hover:scale-105"
        />
      ) : null}
      <span className="absolute inset-0 bg-gradient-to-t from-black/80 via-black/20 to-transparent" />
      {onPlay ? (
        <span className="absolute inset-0 flex items-center justify-center opacity-0 transition-opacity group-hover:opacity-100 group-focus-visible:opacity-100">
          <span className="flex h-12 w-12 items-center justify-center rounded-full bg-white/90 text-slate-900 shadow-lg">
            <PlayIcon size={20} />
          </span>
        </span>
      ) : null}
      <span className="absolute inset-x-3 bottom-2.5 text-white">
        <span className="block truncate text-sm font-semibold">{title}</span>
        <span className="block truncate text-[11px] text-white/75">{subtitle}</span>
      </span>
      {percent !== undefined ? (
        <span className="absolute inset-x-0 bottom-0 h-1 bg-white/20">
          <span className="block h-full" style={{ width: `${percent}%`, backgroundColor: 'var(--mrd-accent)' }} />
        </span>
      ) : null}
    </>
  )
  return onPlay ? (
    <button type="button" tabIndex={tabIndex} onClick={onPlay} className={className}>
      {body}
    </button>
  ) : (
    <Link to="/cinema/item/$itemId" params={{ itemId }} tabIndex={tabIndex} className={className}>
      {body}
    </Link>
  )
}

/** Image, caption and watched share of a half-watched title or its next episode. */
export function continueWatchingCard(cw: ContinueWatchingItem) {
  const code = `S${String(cw.season_number ?? 1).padStart(2, '0')}E${String(cw.episode_number ?? 1).padStart(2, '0')}`
  const isNextUp = Boolean(cw.episode_id && cw.position_ms <= 0)
  return {
    itemId: cw.media_item_id,
    image: cw.still_path ?? cw.backdrop_path ?? cw.poster_path,
    thumbhash: cw.thumbhash,
    title: cw.title,
    subtitle: cw.episode_id
      ? `${isNextUp ? '下一集 · ' : ''}${code} ${cw.episode_title ?? ''}`.trim()
      : `上次看到 ${formatPlaybackClock(cw.position_ms)}`,
    percent: isNextUp
      ? undefined
      : cw.duration_ms > 0
        ? Math.min(100, Math.round((cw.position_ms / cw.duration_ms) * 100))
        : 0,
  }
}

export function EmptyCinemaState({ needsAccount = false }: { needsAccount?: boolean }) {
  return (
    <section className="mrd-surface mx-auto max-w-xl rounded-[28px] p-10 text-center">
      <div
        className="mx-auto flex h-14 w-14 items-center justify-center rounded-2xl"
        style={{ backgroundColor: 'var(--mrd-accent-soft)', color: 'var(--mrd-accent)' }}
      >
        <ClapperboardIcon size={26} />
      </div>
      <h1 className="mt-5 text-xl font-semibold tracking-tight">片库还没有影片</h1>
      <p className="mt-2 text-xs leading-relaxed sm:text-sm" style={{ color: 'var(--mrd-text-secondary)' }}>
        {needsAccount
          ? '先添加 115 账号，再整理网盘里的影片。影片在本地磁盘的话，可以直接去媒体库目录整理。'
          : '在「媒体库目录」整理一次待整理目录或本地文件夹，影片就会出现在这里。'}
      </p>
      <div className="mt-6 flex justify-center gap-3">
        {needsAccount ? (
          <LinkButton variant="primary" to="/storage">
            添加 115 账号
          </LinkButton>
        ) : null}
        <LinkButton variant={needsAccount ? 'soft' : 'primary'} to="/libraries">
          前往媒体库目录
        </LinkButton>
      </div>
    </section>
  )
}
