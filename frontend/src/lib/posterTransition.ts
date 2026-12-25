/** The poster last clicked, so the detail page can draw it before its data arrives. */
let opened: { id: string; title: string; src: string; thumbhash?: string } | null = null

export const POSTER_TRANSITION_NAME = 'mrd-poster'

/** Names the clicked poster so the browser morphs it into the one on the detail page. */
export function openPoster(frame: HTMLElement, poster: NonNullable<typeof opened>) {
  for (const el of document.querySelectorAll<HTMLElement>('[data-poster-origin]')) {
    el.style.viewTransitionName = ''
    delete el.dataset.posterOrigin
  }
  frame.dataset.posterOrigin = ''
  frame.style.viewTransitionName = POSTER_TRANSITION_NAME
  opened = poster
}

export function openedPoster(id: string) {
  return opened?.id === id ? opened : null
}
