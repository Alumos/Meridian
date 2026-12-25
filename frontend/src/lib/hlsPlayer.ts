import type { ErrorData } from 'hls.js'

export interface HlsHandlers {
  /** The server no longer knows this conversion; ask for a new one. */
  onGone: () => void
  onFail: (detail: string | null, code?: string) => void
}

function problem(data: ErrorData) {
  const body = (data.networkDetails as XMLHttpRequest | undefined)?.response as unknown
  try {
    const text = body instanceof ArrayBuffer ? new TextDecoder().decode(body) : String(body ?? '')
    return JSON.parse(text) as { code?: string; detail?: string }
  } catch {
    return null
  }
}

/** Plays a converted film from `startSeconds`; returns the cleanup. */
export function attachHls(video: HTMLVideoElement, url: string, startSeconds: number, handlers: HlsHandlers) {
  let disposed = false
  let dispose = () => {}

  void import('hls.js')
    .then(({ default: Hls }) => {
      if (disposed) return
      if (!Hls.isSupported()) {
        // iPhones without Media Source Extensions play HLS themselves.
        const seek = () => {
          if (startSeconds > 0) video.currentTime = startSeconds
        }
        const fail = () => handlers.onFail(null)
        video.addEventListener('loadedmetadata', seek, { once: true })
        video.addEventListener('error', fail, { once: true })
        video.src = url
        void video.play().catch(() => {})
        dispose = () => {
          video.removeEventListener('loadedmetadata', seek)
          video.removeEventListener('error', fail)
        }
        return
      }
      // The server answers once a segment is ready, which takes a while right after a seek.
      const patient = {
        default: {
          maxTimeToFirstByteMs: 60_000,
          maxLoadTimeMs: 120_000,
          timeoutRetry: { maxNumRetry: 1, retryDelayMs: 0, maxRetryDelayMs: 0 },
          errorRetry: { maxNumRetry: 2, retryDelayMs: 1000, maxRetryDelayMs: 4000 },
        },
      }
      const hls = new Hls({
        startPosition: startSeconds,
        maxBufferLength: 24,
        maxMaxBufferLength: 40,
        backBufferLength: 20,
        manifestLoadPolicy: patient,
        playlistLoadPolicy: patient,
        fragLoadPolicy: patient,
      })
      let recovered = false
      hls.on(Hls.Events.ERROR, (_event, data) => {
        if (!data.fatal) return
        if (data.type === Hls.ErrorTypes.MEDIA_ERROR && !recovered) {
          recovered = true
          hls.recoverMediaError()
          return
        }
        const status = data.response?.code
        if (status === 410) {
          // The film is a little shorter than its header says: let the buffer play out.
          hls.trigger(Hls.Events.BUFFER_EOS, { type: null })
        } else if (status === 404) {
          handlers.onGone()
        } else {
          const reason = problem(data)
          handlers.onFail(reason?.detail ?? null, reason?.code)
        }
      })
      hls.loadSource(url)
      hls.attachMedia(video)
      dispose = () => hls.destroy()
    })
    .catch(() => {
      if (!disposed) handlers.onFail(null)
    })

  return () => {
    disposed = true
    dispose()
  }
}
