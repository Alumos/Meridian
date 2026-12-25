import type { PlaybackSubtitle } from './api'

/** How long to wait before asking again for an embedded track that is still being read. */
const PENDING_RETRY_MS = 4000

/**
 * Shows a subtitle the way the browser draws it, which keeps the positions and styles of ASS files
 * that ArtPlayer's own subtitles would drop. Only the chosen one is attached: browsers may turn on
 * others that match the viewer's language. Embedded tracks are read from where the viewer is, and
 * arrive in parts: the text is fetched again until the server has all of it.
 */
export function showSubtitle(video: HTMLVideoElement, subtitle: PlaybackSubtitle) {
  let delay = 0
  let activeNode: HTMLTrackElement | null = null
  let activeUrl = ''
  let pendingNode: HTMLTrackElement | null = null
  let pendingUrl = ''
  let lastText = ''
  let retry = 0
  let gone = false
  const aborter = new AbortController()

  const applyDelay = (node: HTMLTrackElement, by: number) => {
    const { cues } = node.track
    if (by === 0 || !cues?.length) return
    // A copy: the live list sorts itself again after every change.
    for (const cue of Array.from(cues)) {
      cue.startTime += by
      cue.endTime += by
    }
  }

  let applied = 0
  const shift = () => {
    if (!activeNode) return
    applyDelay(activeNode, delay - applied)
    applied = delay
  }

  const dropTrack = (node: HTMLTrackElement | null, url: string) => {
    if (node) {
      // Takes the current line off the screen, which removing the element alone does not.
      node.track.mode = 'disabled'
      node.remove()
    }
    if (url) URL.revokeObjectURL(url)
  }

  const load = async () => {
    const url = new URL(subtitle.url, window.location.href)
    url.searchParams.set('at', String(Math.floor(video.currentTime)))
    let pending = false
    try {
      const response = await fetch(url, { signal: aborter.signal })
      if (!response.ok) return
      pending = response.headers.get('x-subtitle-pending') === '1'
      const text = await response.text()
      if (gone) return
      if (text && text !== lastText) {
        lastText = text
        dropTrack(pendingNode, pendingUrl)
        const nextUrl = URL.createObjectURL(new Blob([text], { type: 'text/vtt' }))
        const nextNode = document.createElement('track')
        nextNode.kind = 'subtitles'
        nextNode.label = subtitle.label
        nextNode.srclang = subtitle.language ?? ''
        nextNode.src = nextUrl
        pendingNode = nextNode
        pendingUrl = nextUrl
        nextNode.addEventListener(
          'load',
          () => {
            if (gone || pendingNode !== nextNode) {
              dropTrack(nextNode, nextUrl)
              return
            }
            const oldNode = activeNode
            const oldUrl = activeUrl
            activeNode = nextNode
            activeUrl = nextUrl
            pendingNode = null
            pendingUrl = ''
            // Every load brings fresh cues that the delay has not moved yet.
            applied = 0
            shift()
            dropTrack(oldNode, oldUrl)
          },
          { once: true },
        )
        video.append(nextNode)
        nextNode.track.mode = 'showing'
      }
    } catch {
      return
    }
    if (pending && !gone) retry = window.setTimeout(() => void load(), PENDING_RETRY_MS)
  }

  void load()

  return {
    /** Moves the text by some seconds; positive is later. */
    setDelay(seconds: number) {
      delay = seconds
      shift()
    },
    remove() {
      gone = true
      aborter.abort()
      window.clearTimeout(retry)
      dropTrack(pendingNode, pendingUrl)
      pendingNode = null
      pendingUrl = ''
      dropTrack(activeNode, activeUrl)
      activeNode = null
      activeUrl = ''
    },
  }
}
