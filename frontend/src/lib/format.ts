import { ApiClientError } from './api'

/** Extract a user-facing message from an API error only (never leaks browser fetch errors). */
export function errorText(err: unknown, fallback = '请求失败'): string {
  return err instanceof ApiClientError ? err.detail : fallback
}

/** Extract a user-facing message from either an API error or a local Error. */
export function anyErrorText(err: unknown, fallback = '请求失败'): string {
  return err instanceof ApiClientError
    ? err.detail
    : err instanceof Error
      ? err.message
      : fallback
}

export function mediaKindLabel(kind: string | null, emptyFallback = '未定类型'): string {
  switch (kind) {
    case 'movie':
      return '电影'
    case 'tv':
      return '剧集'
    case 'anime':
      return '动画'
    default:
      return kind ?? emptyFallback
  }
}

export function formatTime(iso: string): string {
  return new Date(iso).toLocaleString(undefined, {
    month: 'numeric',
    day: 'numeric',
    hour: '2-digit',
    minute: '2-digit',
  })
}

export function tmdbUrl(kind: string | null, id: number | string): string {
  return `https://www.themoviedb.org/${kind === 'movie' ? 'movie' : 'tv'}/${id}`
}

export function absoluteUrl(path: string): string {
  return typeof window !== 'undefined' ? `${window.location.origin}${path}` : path
}

export async function copyToClipboard(text: string): Promise<boolean> {
  try {
    await navigator.clipboard.writeText(text)
    return true
  } catch {
    return false
  }
}

/** `[3, 4, 5, 9]` → `3–5、9`. */
export function episodeRanges(nums: number[]): string {
  const parts: string[] = []
  let start = nums[0]
  let prev = nums[0]
  for (const n of [...nums.slice(1), Number.NaN]) {
    if (n === prev + 1) {
      prev = n
      continue
    }
    parts.push(start === prev ? `${start}` : `${start}–${prev}`)
    start = n
    prev = n
  }
  return parts.join('、')
}
