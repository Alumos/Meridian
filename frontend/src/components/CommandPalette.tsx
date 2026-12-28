import { useEffect, useId, useState, type ReactNode } from 'react'
import { Dialog as Base } from '@base-ui/react/dialog'
import { keepPreviousData, useQuery } from '@tanstack/react-query'
import { useNavigate } from '@tanstack/react-router'
import { AnimatePresence, motion } from 'motion/react'
import { ClapperboardIcon, CompassIcon, MessageIcon, SearchIcon, SunIcon } from './Icons'
import { NAV_GROUPS } from './nav'
import { THEME_OPTIONS, useTheme } from './ThemeToggle'
import { fetchCinemaItems, mediaImageUrl, type SessionUserInfo } from '../lib/api'

const OPEN_EVENT = 'mrd:command-palette'

export const IS_MAC = /Mac|iPhone|iPad/.test(navigator.platform)

export function openCommandPalette() {
  window.dispatchEvent(new Event(OPEN_EVENT))
}

interface Command {
  id: string
  group: string
  label: string
  hint?: string
  /** Extra words that find it, next to the label. */
  keywords?: string
  icon?: ReactNode
  poster?: string | null
  run: () => void
}

/** ⌘K: jump to a page or a title, or switch the theme, from anywhere. */
export function CommandPalette({ user }: { user: SessionUserInfo }) {
  const [open, setOpen] = useState(false)

  useEffect(() => {
    const show = () => setOpen(true)
    const onKey = (e: KeyboardEvent) => {
      if (e.key.toLowerCase() !== 'k' || !(IS_MAC ? e.metaKey : e.ctrlKey) || e.altKey || e.shiftKey) return
      e.preventDefault()
      setOpen((was) => !was && !document.fullscreenElement && !document.querySelector('[role="dialog"]'))
    }
    window.addEventListener(OPEN_EVENT, show)
    window.addEventListener('keydown', onKey)
    return () => {
      window.removeEventListener(OPEN_EVENT, show)
      window.removeEventListener('keydown', onKey)
    }
  }, [])

  return (
    <Base.Root open={open} onOpenChange={setOpen}>
      <AnimatePresence>
        {open ? (
          <Base.Portal keepMounted>
            <Base.Backdrop
              className="fixed inset-0 z-[100] bg-black/45"
              render={<motion.div initial={{ opacity: 0 }} animate={{ opacity: 1 }} exit={{ opacity: 0 }} transition={{ duration: 0.15 }} />}
            />
            <Base.Popup
              aria-label="搜索"
              className="fixed inset-x-4 top-[12dvh] z-[100] mx-auto flex max-h-[min(32rem,70dvh)] max-w-xl flex-col overflow-hidden rounded-[22px] border outline-none"
              style={{
                backgroundColor: 'var(--mrd-bg-popover)',
                borderColor: 'var(--mrd-border-strong)',
                boxShadow: 'var(--mrd-shadow-popover)',
              }}
              render={
                <motion.div
                  initial={{ opacity: 0, scale: 0.97, y: -10 }}
                  animate={{ opacity: 1, scale: 1, y: 0, transition: { type: 'spring', bounce: 0.2, duration: 0.35 } }}
                  exit={{ opacity: 0, scale: 0.98, y: -6, transition: { duration: 0.12 } }}
                />
              }
            >
              <PaletteBody user={user} close={() => setOpen(false)} />
            </Base.Popup>
          </Base.Portal>
        ) : null}
      </AnimatePresence>
    </Base.Root>
  )
}

function PaletteBody({ user, close }: { user: SessionUserInfo; close: () => void }) {
  const navigate = useNavigate()
  const { setPreference } = useTheme()
  const listId = useId()
  const [input, setInput] = useState('')
  const [q, setQ] = useState('')
  const [active, setActive] = useState(0)
  const text = input.trim().toLowerCase()

  useEffect(() => {
    const timer = window.setTimeout(() => setQ(text), 180)
    return () => window.clearTimeout(timer)
  }, [text])

  const titles = useQuery({
    queryKey: ['cinema', 'items', 'palette', q],
    queryFn: () => fetchCinemaItems({ q, limit: 8 }),
    enabled: q !== '',
    placeholderData: keepPreviousData,
  })

  const pages: Command[] = [
    { id: '/cinema', group: '页面', label: '内置影院', keywords: 'cinema 播放 观看', icon: <ClapperboardIcon size={16} />, run: () => void navigate({ to: '/cinema' }) },
    ...(user.role === 'super_admin'
      ? [
          ...NAV_GROUPS.flatMap((group) =>
            group.items.map((item) => ({
              id: item.to,
              group: '页面',
              label: item.label,
              keywords: item.keywords,
              icon: item.icon,
              run: () => void navigate({ to: item.to }),
            })),
          ),
          { id: '/assistant', group: '页面', label: '助手', keywords: 'ai 对话 聊天', icon: <MessageIcon size={16} />, run: () => void navigate({ to: '/assistant' }) },
        ]
      : user.can_request
        ? [{ id: '/discover', group: '页面', label: '求片', keywords: 'discover 榜单 搜片', icon: <CompassIcon size={16} />, run: () => void navigate({ to: '/discover' }) }]
        : []),
  ]
  const themes: Command[] = THEME_OPTIONS.map((opt) => ({
    id: `theme:${opt.id}`,
    group: '外观',
    label: opt.label,
    keywords: 'theme 主题 外观 颜色',
    icon: <SunIcon size={16} />,
    run: () => setPreference(opt.id),
  }))
  const matches = (c: Command) => `${c.label} ${c.keywords ?? ''}`.toLowerCase().includes(text)
  const works: Command[] =
    text && q
      ? (titles.data?.items ?? []).map((item) => ({
          id: item.id,
          group: '影片',
          label: item.title,
          hint: item.release_year ? String(item.release_year) : undefined,
          poster: mediaImageUrl(item.poster_path, 360),
          run: () => void navigate({ to: '/cinema/item/$itemId', params: { itemId: item.id } }),
        }))
      : []
  const commands = text ? [...pages.filter(matches), ...works, ...themes.filter(matches)] : pages
  const current = Math.min(active, commands.length - 1)
  const run = (command: Command | undefined) => {
    if (!command) return
    close()
    command.run()
  }

  return (
    <>
      <div className="flex shrink-0 items-center gap-3 border-b px-5" style={{ borderColor: 'var(--mrd-border-subtle)' }}>
        <SearchIcon size={17} className="shrink-0 opacity-50" />
        <input
          autoFocus
          role="combobox"
          aria-expanded
          aria-controls={listId}
          aria-activedescendant={commands[current] ? `${listId}-${current}` : undefined}
          aria-label="搜索页面与影片"
          placeholder="搜索页面与影片"
          value={input}
          onChange={(e) => {
            setInput(e.target.value)
            setActive(0)
          }}
          onKeyDown={(e) => {
            // Enter and the arrows belong to the input method while it composes.
            if (e.nativeEvent.isComposing) return
            if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
              e.preventDefault()
              if (commands.length) setActive((current + (e.key === 'ArrowDown' ? 1 : -1) + commands.length) % commands.length)
            } else if (e.key === 'Enter') {
              e.preventDefault()
              run(commands[current])
            }
          }}
          className="h-14 min-w-0 flex-1 bg-transparent text-base outline-none placeholder:text-[var(--mrd-text-tertiary)]"
        />
      </div>
      <div id={listId} role="listbox" aria-label="结果" className="min-h-0 flex-1 scroll-py-2 overflow-y-auto overscroll-contain p-2">
        {commands.length === 0 ? (
          <p className="py-10 text-center text-xs" style={{ color: 'var(--mrd-text-tertiary)' }}>
            {titles.isFetching || text !== q ? '正在搜索…' : '没有找到'}
          </p>
        ) : null}
        {commands.map((command, index) => (
          <div key={command.id} role="presentation">
            {text && command.group !== commands[index - 1]?.group ? (
              <p className="px-3 pb-1 pt-2 text-[11px] font-medium" style={{ color: 'var(--mrd-text-tertiary)' }}>
                {command.group}
              </p>
            ) : null}
            <div
              id={`${listId}-${index}`}
              role="option"
              aria-selected={index === current}
              ref={index === current ? scrollToOption : undefined}
              onPointerMove={() => setActive(index)}
              onClick={() => run(command)}
              className="flex cursor-pointer items-center gap-3 rounded-xl px-3 py-2 text-sm"
              style={
                index === current
                  ? { backgroundColor: 'var(--mrd-accent-soft)', color: 'var(--mrd-accent)' }
                  : undefined
              }
            >
              {command.poster !== undefined ? (
                <span className="h-11 w-8 shrink-0 overflow-hidden rounded-md" style={{ backgroundColor: 'var(--mrd-bg-subtle)' }}>
                  {command.poster ? <img src={command.poster} alt="" decoding="async" className="h-full w-full object-cover" /> : null}
                </span>
              ) : (
                <span className="grid h-5 w-5 shrink-0 place-items-center opacity-80">{command.icon}</span>
              )}
              <span className="min-w-0 flex-1 truncate">{command.label}</span>
              {command.hint ? (
                <span className="shrink-0 font-mono text-xs" style={{ color: 'var(--mrd-text-tertiary)' }}>
                  {command.hint}
                </span>
              ) : null}
            </div>
          </div>
        ))}
      </div>
    </>
  )
}

function scrollToOption(el: HTMLElement | null) {
  el?.scrollIntoView({ block: 'nearest' })
}
