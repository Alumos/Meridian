import { createContext, useContext, useEffect, useState, type ReactNode } from 'react'
import { useQuery, useQueryClient } from '@tanstack/react-query'
import {
  activeBadgesKey,
  activeThemeKey,
  fetchActiveTheme,
  fetchMe,
  subscribeServerEvents,
  type PluginThemeSpec,
} from '../lib/api'

export type ThemePreference = 'system' | 'light' | 'deep-space' | 'oled-black'

interface ThemeContextValue {
  preference: ThemePreference
  setPreference: (pref: ThemePreference) => void
  resolvedTheme: ReturnType<typeof resolveTheme>
  reducedGlass: boolean
  setReducedGlass: (reduced: boolean) => void
}

const ThemeContext = createContext<ThemeContextValue | null>(null)

const STORAGE_THEME_KEY = 'meridian:theme-preference'
const STORAGE_GLASS_KEY = 'meridian:reduced-glass'

function resolveTheme(pref: ThemePreference): 'light' | 'deep-space' | 'oled-black' {
  if (pref !== 'system') return pref
  if (typeof window !== 'undefined' && window.matchMedia('(prefers-color-scheme: light)').matches) {
    return 'light'
  }
  return 'deep-space'
}

export function ThemeProvider({ children }: { children: ReactNode }) {
  const [preference, setPreference] = useState<ThemePreference>(() => {
    const saved = typeof window !== 'undefined' ? window.localStorage.getItem(STORAGE_THEME_KEY) : null
    if (saved === 'light' || saved === 'deep-space' || saved === 'oled-black' || saved === 'system') {
      return saved
    }
    return 'deep-space'
  })

  const [reducedGlass, setReducedGlass] = useState<boolean>(() => {
    return typeof window !== 'undefined' && window.localStorage.getItem(STORAGE_GLASS_KEY) === 'true'
  })

  const [resolvedTheme, setResolvedTheme] = useState(() => resolveTheme(preference))

  useEffect(() => {
    window.localStorage.setItem(STORAGE_THEME_KEY, preference)
    const apply = () => {
      const mode = resolveTheme(preference)
      document.documentElement.setAttribute('data-theme', mode)
      setResolvedTheme(mode)
    }
    apply()

    if (preference !== 'system') return
    const mq = window.matchMedia('(prefers-color-scheme: light)')
    mq.addEventListener('change', apply)
    return () => mq.removeEventListener('change', apply)
  }, [preference])

  useEffect(() => {
    window.localStorage.setItem(STORAGE_GLASS_KEY, String(reducedGlass))
    document.documentElement.setAttribute('data-glass', reducedGlass ? 'reduced' : 'liquid')
  }, [reducedGlass])

  return (
    <ThemeContext.Provider value={{ preference, setPreference, resolvedTheme, reducedGlass, setReducedGlass }}>
      {children}
    </ThemeContext.Provider>
  )
}

export function useTheme() {
  const ctx = useContext(ThemeContext)
  if (!ctx) throw new Error('useTheme must be used inside ThemeProvider')
  return ctx
}

export const THEME_OPTIONS: { id: ThemePreference; label: string }[] = [
  { id: 'system', label: '跟随系统' },
  { id: 'light', label: '浅色' },
  { id: 'deep-space', label: '深空' },
  { id: 'oled-black', label: '纯黑' },
]


export function PluginThemeBridge() {
  const { resolvedTheme } = useTheme()
  const queryClient = useQueryClient()
  // Authentication is loaded by the router; only observe it here.
  const session = useQuery({ queryKey: ['auth', 'me'], queryFn: fetchMe, enabled: false })
  const active = useQuery({ queryKey: activeThemeKey, queryFn: fetchActiveTheme, staleTime: 60_000, retry: false, refetchInterval: 60_000 })
  const theme = active.data?.active ? active.data.theme : null

  useEffect(() => {
    if (!session.data) return
    const refreshTheme = () => void queryClient.invalidateQueries({ queryKey: activeThemeKey })
    const refreshBadges = () => void queryClient.invalidateQueries({ queryKey: activeBadgesKey })
    const refreshAll = () => {
      refreshTheme()
      refreshBadges()
    }
    return subscribeServerEvents({
      onThemeUpdated: refreshTheme,
      onBadgesUpdated: refreshBadges,
      onResync: refreshAll,
      onConnected: refreshAll,
    })
  }, [session.data, queryClient])

  useEffect(() => {
    if (!theme) return
    const root = document.documentElement
    const values = { ...theme.tokens, ...(resolvedTheme === 'light' ? theme.light_tokens : theme.dark_tokens) }
    if (theme.glass) {
      values['--mrd-glass-blur'] = `${theme.glass.blur_px}px`
      values['--mrd-glass-saturate'] = `${theme.glass.saturate_pct}%`
      values['--mrd-surface-blur'] = `${theme.glass.surface_blur_px}px`
    }
    const prior = Object.keys(values).map((key) => [key, root.style.getPropertyValue(key), root.style.getPropertyPriority(key)] as const)
    for (const [key, value] of Object.entries(values)) root.style.setProperty(key, value)
    root.dataset.pluginTheme = 'active'
    root.dataset.pluginThemeStyle = theme.button_style
    return () => {
      for (const [key, value, priority] of prior) {
        if (value) root.style.setProperty(key, value, priority)
        else root.style.removeProperty(key)
      }
      delete root.dataset.pluginTheme
      delete root.dataset.pluginThemeStyle
    }
  }, [theme, resolvedTheme])

  const wallpaper = theme?.wallpaper
  return wallpaper && /^\/api\/v1\/theme\/wallpaper\?v=[0-9a-f]+$/.test(wallpaper.url)
    ? <ThemeWallpaper wallpaper={wallpaper} light={resolvedTheme === 'light'} />
    : null
}

function ThemeWallpaper({ wallpaper, light }: { wallpaper: NonNullable<PluginThemeSpec['wallpaper']>; light: boolean }) {
  const [displayedUrl, setDisplayedUrl] = useState<string | null>(null)

  useEffect(() => {
    if (!displayedUrl) return
    return () => URL.revokeObjectURL(displayedUrl)
  }, [displayedUrl])

  useEffect(() => {
    const controller = new AbortController()
    const load = async () => {
      try {
        const res = await fetch(wallpaper.url, {
          signal: controller.signal,
          credentials: 'same-origin',
          referrerPolicy: 'no-referrer',
        })
        if (!res.ok) {
          if (res.status === 404 && !controller.signal.aborted) setDisplayedUrl(null)
          return
        }
        if (!res.headers.get('content-type')?.startsWith('image/')) return
        const blob = await res.blob()
        if (!controller.signal.aborted) setDisplayedUrl(URL.createObjectURL(blob))
      } catch {
        // Keep the displayed image on cancellation or a network error.
      }
    }
    void load()
    return () => controller.abort()
  }, [wallpaper.url])

  if (!displayedUrl) return null
  return (
    <div className="mrd-theme-wallpaper" aria-hidden="true">
      <img src={displayedUrl} alt="" referrerPolicy="no-referrer" style={{
        opacity: wallpaper.opacity, objectPosition: wallpaper.position, filter: `blur(${wallpaper.blur_px}px)`,
      }} />
      <div style={{ backgroundColor: light ? wallpaper.overlay_light ?? 'rgba(255, 245, 250, 0.30)' : wallpaper.overlay_dark ?? 'rgba(15, 12, 28, 0.48)' }} />
    </div>
  )
}
