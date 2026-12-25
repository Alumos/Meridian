import { useState } from 'react'
import { useQuery, useQueryClient } from '@tanstack/react-query'
import { CinemaNavBar } from '../components/CinemaNavBar'
import { CinemaPlayerOverlay, type ActivePlaybackTarget } from '../components/CinemaPlayerOverlay'
import { collectionYears } from '../components/CollectionGrid'
import { StarIcon } from '../components/Icons'
import { cardPlaybackTarget, POSTER_GRID, PosterCard } from '../components/MediaCards'
import { fetchCollection, mediaImageUrl, type CinemaItemCard, type SessionUserInfo } from '../lib/api'

export function CinemaCollectionPage({ user, collectionId }: { user: SessionUserInfo; collectionId: string }) {
  const queryClient = useQueryClient()
  const [activePlayback, setActivePlayback] = useState<ActivePlaybackTarget | null>(null)
  const query = useQuery({
    queryKey: ['cinema', 'collection', collectionId],
    queryFn: () => fetchCollection(collectionId),
  })
  const collection = query.data?.collection
  const backdrop = mediaImageUrl(collection?.backdrop_path ?? null)

  const play = (card: CinemaItemCard) => {
    const target = cardPlaybackTarget(card)
    if (target) setActivePlayback(target)
  }

  return (
    <div className="relative min-h-screen pb-16">
      <div className="mrd-ambient-bg" />
      <CinemaNavBar user={user} backToCinema showFilters={false} />
      <main className="mx-auto mt-4 max-w-[1440px] space-y-6 px-4 sm:px-8">
        {collection ? (
          <>
            <section
              className="relative flex min-h-[210px] flex-col justify-end overflow-hidden rounded-[28px] border bg-slate-900 p-5 text-white shadow-2xl sm:min-h-[320px] sm:p-10"
              style={{ borderColor: 'var(--mrd-border-subtle)' }}
            >
              {backdrop ? <img src={backdrop} alt="" className="absolute inset-0 h-full w-full object-cover" /> : null}
              <span className="absolute inset-0 bg-gradient-to-t from-black/85 via-black/35 to-transparent" />
              <h1 className="relative text-2xl font-bold tracking-tight sm:text-4xl">{collection.name}</h1>
              <p className="relative mt-2 flex items-center gap-3 text-sm text-white/80">
                <span>{collection.item_count} 部</span>
                <span>{collectionYears(collection)}</span>
                {collection.rating ? (
                  <span className="inline-flex items-center gap-1 text-amber-300">
                    <StarIcon size={12} />
                    {collection.rating.toFixed(1)}
                  </span>
                ) : null}
              </p>
            </section>
            <div className={POSTER_GRID}>
              {query.data?.items.map((card) => (
                <PosterCard key={card.id} card={card} onQuickPlay={play} />
              ))}
            </div>
          </>
        ) : (
          <div
            className="mrd-surface flex min-h-[40vh] items-center justify-center rounded-[28px] text-sm"
            style={{ color: 'var(--mrd-text-secondary)' }}
          >
            {query.isError ? '没有找到这个合集。' : '正在载入合集…'}
          </div>
        )}
      </main>
      <CinemaPlayerOverlay
        target={activePlayback}
        onClose={() => setActivePlayback(null)}
        onProgressSynced={() => void queryClient.invalidateQueries({ queryKey: ['cinema'] })}
      />
    </div>
  )
}
