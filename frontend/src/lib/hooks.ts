import { useEffect, useRef, useState, type RefObject } from 'react'
import { useMutation, useQueryClient } from '@tanstack/react-query'
import { useNavigate } from '@tanstack/react-router'
import { logout } from './api'
import { copyToClipboard } from './format'

export function useLogout() {
  const navigate = useNavigate()
  const queryClient = useQueryClient()
  return useMutation({
    mutationFn: logout,
    onSuccess: async () => {
      queryClient.removeQueries({ queryKey: ['auth', 'me'] })
      queryClient.removeQueries({ queryKey: ['system', 'overview'] })
      await navigate({ to: '/login' })
    },
  })
}

export function useInfiniteScrollSentinel<T extends HTMLElement = HTMLDivElement>({
  hasNextPage,
  isFetchingNextPage,
  fetchNextPage,
  rootMargin = '800px 0px',
}: {
  hasNextPage: boolean | undefined
  isFetchingNextPage: boolean
  fetchNextPage: () => unknown
  rootMargin?: string
}): RefObject<T | null> {
  const ref = useRef<T>(null)
  useEffect(() => {
    const el = ref.current
    if (!el || !hasNextPage) return
    const observer = new IntersectionObserver(
      ([entry]) => {
        if (entry.isIntersecting && !isFetchingNextPage) void fetchNextPage()
      },
      { rootMargin },
    )
    observer.observe(el)
    return () => observer.disconnect()
  }, [hasNextPage, isFetchingNextPage, fetchNextPage, rootMargin])
  return ref
}

export function useCopiedFlag(timeoutMs = 1800) {
  const [copiedKey, setCopiedKey] = useState<string | null>(null)
  const timerRef = useRef<number | null>(null)
  useEffect(() => () => {
    if (timerRef.current !== null) window.clearTimeout(timerRef.current)
  }, [])
  const copy = async (value: string, key = 'default') => {
    if (await copyToClipboard(value)) {
      if (timerRef.current !== null) window.clearTimeout(timerRef.current)
      setCopiedKey(key)
      timerRef.current = window.setTimeout(() => {
        timerRef.current = null
        setCopiedKey(null)
      }, timeoutMs)
    }
  }
  return { copiedKey, isCopied: (key = 'default') => copiedKey === key, copy }
}
