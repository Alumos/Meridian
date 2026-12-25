import { useInfiniteQuery } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import { fetchCollections, mediaImageUrl, type CollectionSummary } from '../lib/api'
import { useInfiniteScrollSentinel } from '../lib/hooks'
import { ClapperboardIcon } from './Icons'
import { POSTER_GRID } from './MediaCards'

const PAGE = 60

export function collectionYears(c: CollectionSummary): string {
  if (!c.first_year) return ''
  return c.last_year && c.last_year !== c.first_year ? `${c.first_year}–${c.last_year}` : String(c.first_year)
}

function CollectionCard({ item }: { item: CollectionSummary }) {
  const poster = mediaImageUrl(item.poster_path, 360)
  return (
    <Link to="/cinema/collection/$collectionId" params={{ collectionId: String(item.tmdb_id) }} className="group block">
      {/* Two sheets behind the poster mark it as a stack of films. */}
      <div className="relative pt-2">
        <span className="absolute inset-x-4 top-0 sm:inset-x-5 h-6 rounded-t-[14px] opacity-40" style={{ backgroundColor: 'var(--mrd-border-strong)' }} />
        <span className="absolute inset-x-2 top-1 sm:inset-x-2.5 h-6 rounded-t-[16px] opacity-70" style={{ backgroundColor: 'var(--mrd-border-strong)' }} />
        <div
          className="relative aspect-[2/3] overflow-hidden rounded-[16px] border shadow-sm transition-shadow duration-200 group-hover:shadow-xl sm:rounded-[20px]"
          style={{ backgroundColor: 'var(--mrd-bg-popover)', borderColor: 'var(--mrd-border-subtle)' }}
        >
          {poster ? (
            <img
              src={poster}
              alt={item.name}
              loading="lazy"
              className="h-full w-full object-cover transition-transform duration-300 group-hover:scale-105"
            />
          ) : (
            <div className="flex h-full items-center justify-center" style={{ color: 'var(--mrd-text-tertiary)' }}>
              <ClapperboardIcon size={28} />
            </div>
          )}
          <span className="absolute right-2 top-2 rounded-full bg-black/65 px-2 py-0.5 text-[10px] font-semibold text-white backdrop-blur-md">
            {item.item_count} 部
          </span>
        </div>
      </div>
      <p className="mt-2 truncate px-0.5 text-[13px] font-semibold tracking-tight sm:text-sm group-hover:text-[var(--mrd-accent)]">
        {item.name}
      </p>
      <p className="truncate px-0.5 text-[11px]" style={{ color: 'var(--mrd-text-tertiary)' }}>
        {collectionYears(item)}
      </p>
    </Link>
  )
}

/** Every film series with at least two films in the library, loaded as the page scrolls. */
export function CollectionGrid({ query }: { query: string }) {
  const collections = useInfiniteQuery({
    queryKey: ['cinema', 'collections', query],
    queryFn: ({ pageParam }) => fetchCollections({ q: query, offset: pageParam, limit: PAGE }),
    initialPageParam: 0,
    getNextPageParam: (last, pages) => {
      const loaded = pages.reduce((n, p) => n + p.items.length, 0)
      return last.items.length > 0 && loaded < last.total ? loaded : undefined
    },
  })
  const items = collections.data?.pages.flatMap((p) => p.items) ?? []
  const moreRef = useInfiniteScrollSentinel(collections)

  if (collections.isLoading || items.length === 0) {
    return (
      <div className="mrd-surface rounded-[24px] p-12 text-center text-sm" style={{ color: 'var(--mrd-text-secondary)' }}>
        {collections.isLoading
          ? '正在载入合集…'
          : collections.isError
            ? '合集载入失败，请稍后重试。'
            : query
              ? '没有找到匹配的合集。'
              : '同一系列有两部以上电影入库后，会在这里自动成为合集。'}
      </div>
    )
  }
  return (
    <>
      <div className={POSTER_GRID}>
        {items.map((c) => (
          <CollectionCard key={c.tmdb_id} item={c} />
        ))}
      </div>
      {collections.hasNextPage ? <div ref={moreRef} className="h-px" /> : null}
    </>
  )
}
