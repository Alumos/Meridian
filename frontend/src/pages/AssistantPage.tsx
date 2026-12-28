import { useEffect, useLayoutEffect, useRef, useState, type FormEvent, type KeyboardEvent, type ReactNode } from 'react'
import { useMutation, useQuery, useQueryClient, type QueryClient } from '@tanstack/react-query'
import { Button } from '../components/Button'
import { AppShell } from '../components/AppShell'
import { notify } from '../components/Toaster'
import { BotHtml, Markdown } from '../components/assistant/RichText'
import {
  ArrowUpIcon,
  CheckIcon,
  ChevronDownIcon,
  EditIcon,
  ExternalLinkIcon,
  MessageIcon,
  PlusIcon,
  SettingsIcon,
  StarIcon,
  StopIcon,
  TrashIcon,
  XIcon,
} from '../components/Icons'
import {
  ApiClientError,
  createAssistantSession,
  deleteAssistantSession,
  fetchAssistantState,
  formatBytes,
  formatRelativeTime,
  listAssistantMessages,
  listAssistantSessions,
  mediaImageUrl,
  pressAssistantButton,
  renameAssistantSession,
  sendAssistantMessage,
  stopAssistantTurn,
  subscribeServerEvents,
  updateAssistantSettings,
  type AssistantCard,
  type AssistantMessage,
  type AssistantMessagesPage,
  type AssistantSession,
  type AssistantSettings,
  type SessionUserInfo,
} from '../lib/api'

const STATE_KEY = ['assistant', 'state'] as const
const SESSIONS_KEY = ['assistant', 'sessions'] as const
const messagesKey = (id: string) => ['assistant', 'messages', id] as const

import { errorText as baseErrorText, tmdbUrl } from '../lib/format'

function errorText(err: unknown) {
  return baseErrorText(err, '操作失败，请稍后再试')
}

function sortSessions(list: AssistantSession[]) {
  return [...list].sort((a, b) => b.updated_at.localeCompare(a.updated_at))
}

function upsertMessage(qc: QueryClient, msg: AssistantMessage) {
  qc.setQueryData<AssistantMessagesPage>(messagesKey(msg.session_id), (prev) => {
    if (!prev) return prev
    const at = prev.messages.findIndex((m) => m.id === msg.id)
    if (at >= 0) {
      const next = prev.messages.slice()
      next[at] = msg
      return { ...prev, messages: next }
    }
    const next = [...prev.messages, msg].sort(
      (a, b) => a.created_at.localeCompare(b.created_at) || a.id.localeCompare(b.id),
    )
    return { ...prev, messages: next }
  })
}

function upsertSession(qc: QueryClient, session: AssistantSession) {
  qc.setQueryData<AssistantSession[]>(SESSIONS_KEY, (prev) => {
    if (!prev) return prev
    const rest = prev.filter((s) => s.id !== session.id)
    return sortSessions([...rest, session])
  })
}

function openPopup(id: string) {
  window.open(`/assistant?s=${id}&popup=1`, `meridian-assistant-${id}`, 'popup,width=560,height=820')
}

/** Keeps the assistant caches in step with every open window. */
function useAssistantEvents() {
  const qc = useQueryClient()
  useEffect(
    () =>
      subscribeServerEvents({
        onAssistantMessage: (msg) => upsertMessage(qc, msg),
        onAssistantSession: (s) => upsertSession(qc, s),
        onAssistantSessionsDeleted: (ids) => {
          qc.setQueryData<AssistantSession[]>(SESSIONS_KEY, (prev) => prev?.filter((s) => !ids.includes(s.id)))
          for (const id of ids) qc.removeQueries({ queryKey: messagesKey(id) })
          void qc.invalidateQueries({ queryKey: STATE_KEY })
        },
        onAssistantTurn: ({ session_id, running }) => {
          qc.setQueryData<AssistantSession[]>(SESSIONS_KEY, (prev) =>
            prev?.map((s) => (s.id === session_id ? { ...s, running } : s)),
          )
          if (!running) void qc.invalidateQueries({ queryKey: STATE_KEY })
        },
        onConnected: () => void qc.invalidateQueries({ queryKey: ['assistant'] }),
        onResync: () => void qc.invalidateQueries({ queryKey: ['assistant'] }),
      }),
    [qc],
  )
}

export function AssistantPage({
  user,
  sessionId,
  popup,
}: {
  user: SessionUserInfo
  sessionId?: string
  popup?: boolean
}) {
  useAssistantEvents()
  const qc = useQueryClient()
  const stateQuery = useQuery({ queryKey: STATE_KEY, queryFn: fetchAssistantState })
  const sessionsQuery = useQuery({ queryKey: SESSIONS_KEY, queryFn: listAssistantSessions })
  const sessions = sessionsQuery.data ?? []
  const [picked, setPicked] = useState<string | undefined>(sessionId)
  const active = sessions.find((s) => s.id === picked) ?? (popup ? undefined : sessions[0])
  const [listOpen, setListOpen] = useState(false)

  useEffect(() => {
    if (popup && active) document.title = `${active.title || '新对话'} · Meridian 助手`
  }, [popup, active])

  const createMutation = useMutation({
    mutationFn: () => createAssistantSession(),
    onSuccess: (s) => {
      upsertSession(qc, s)
      qc.setQueryData<AssistantMessagesPage>(messagesKey(s.id), { messages: [], has_more: false })
      setPicked(s.id)
    },
    onError: (err) => notify({ kind: 'err', text: errorText(err) }),
  })

  const chat = (
    <ChatPane
      key={active?.id ?? 'none'}
      session={active}
      aiModel={stateQuery.data?.ai_model ?? null}
      ensureSession={async () => {
        if (active) return active.id
        const s = await createMutation.mutateAsync()
        return s.id
      }}
      compact={popup}
    />
  )

  if (popup) {
    return (
      <div className="relative flex h-dvh flex-col gap-2 p-2">
        <div className="mrd-ambient-bg" />
        <div className="mrd-glass flex min-h-0 flex-1 flex-col rounded-[22px]">
          <div className="flex items-center gap-2 border-b px-4 py-2.5" style={{ borderColor: 'var(--mrd-border-subtle)' }}>
            <MessageIcon size={15} style={{ color: 'var(--mrd-accent)' }} />
            <p className="min-w-0 flex-1 truncate text-sm font-semibold">{active?.title || '新对话'}</p>
            {active?.running && <RunningDot />}
          </div>
          {sessionsQuery.isLoading ? null : chat}
        </div>
      </div>
    )
  }

  return (
    <AppShell
      user={user}
      title="助手"
      fill
      headerActions={
        <span
          className="hidden max-w-56 truncate rounded-full px-2.5 py-1 text-[11px] font-medium sm:inline"
          style={{
            backgroundColor: stateQuery.data?.ai_model ? 'var(--mrd-accent-soft)' : 'var(--mrd-bg-subtle)',
            color: stateQuery.data?.ai_model ? 'var(--mrd-accent)' : 'var(--mrd-text-tertiary)',
          }}
          title={stateQuery.data?.ai_model ? '自由提问由这个模型回答' : '在「系统与凭据库」配置 AI 接口后可自由提问'}
        >
          {stateQuery.data ? stateQuery.data.ai_model ?? '未接入大模型' : '…'}
        </span>
      }
    >
      <div className="flex min-h-0 flex-1 flex-col gap-3">
        <div className="relative grid min-h-[20rem] flex-1 grid-cols-1 gap-3 lg:grid-cols-[15.5rem_minmax(0,1fr)]">
          <SessionList
            sessions={sessions}
            activeId={active?.id}
            loading={sessionsQuery.isLoading}
            open={listOpen}
            onClose={() => setListOpen(false)}
            onPick={(id) => {
              setPicked(id)
              setListOpen(false)
            }}
            onCreate={() => {
              createMutation.mutate()
              setListOpen(false)
            }}
            creating={createMutation.isPending}
          />
          <section className="mrd-glass flex min-h-0 flex-col rounded-[22px]">
            <div className="flex items-center gap-1 border-b px-2 py-1.5 lg:hidden" style={{ borderColor: 'var(--mrd-border-subtle)' }}>
              <button
                type="button"
                onClick={() => setListOpen(true)}
                className="flex min-w-0 flex-1 cursor-pointer items-center gap-2 rounded-xl px-2 py-1.5 text-left"
                aria-label="会话列表"
              >
                <span className="min-w-0 truncate text-sm font-semibold">{active?.title || '新对话'}</span>
                <ChevronDownIcon size={15} className="shrink-0" style={{ color: 'var(--mrd-text-tertiary)' }} />
                {active?.running && <RunningDot />}
              </button>
              <Button
                variant="ghost"
                size="icon"
                onClick={() => createMutation.mutate()}
                disabled={createMutation.isPending}
                aria-label="新对话"
                style={{ color: 'var(--mrd-accent)' }}
              >
                <PlusIcon size={17} />
              </Button>
            </div>
            {chat}
          </section>
        </div>
      </div>
    </AppShell>
  )
}

function RunningDot() {
  return (
    <span className="relative flex size-2 shrink-0" aria-label="正在回复">
      <span className="absolute inline-flex size-full animate-ping rounded-full opacity-60" style={{ backgroundColor: 'var(--mrd-accent)' }} />
      <span className="relative inline-flex size-2 rounded-full" style={{ backgroundColor: 'var(--mrd-accent)' }} />
    </span>
  )
}

function SessionList({
  sessions,
  activeId,
  loading,
  open,
  onClose,
  onPick,
  onCreate,
  creating,
}: {
  sessions: AssistantSession[]
  activeId?: string
  loading: boolean
  open: boolean
  onClose: () => void
  onPick: (id: string) => void
  onCreate: () => void
  creating: boolean
}) {
  const qc = useQueryClient()
  const [editing, setEditing] = useState<string | null>(null)
  const [draft, setDraft] = useState('')
  const [showSettings, setShowSettings] = useState(false)
  const stateQuery = useQuery({ queryKey: STATE_KEY, queryFn: fetchAssistantState })

  const rename = useMutation({
    mutationFn: ({ id, title }: { id: string; title: string }) => renameAssistantSession(id, title),
    onSuccess: (s) => {
      upsertSession(qc, s)
      setEditing(null)
    },
    onError: (err) => notify({ kind: 'err', text: errorText(err) }),
  })
  const remove = useMutation({
    mutationFn: deleteAssistantSession,
    onSuccess: (_, id) => {
      qc.setQueryData<AssistantSession[]>(SESSIONS_KEY, (prev) => prev?.filter((s) => s.id !== id))
      qc.removeQueries({ queryKey: messagesKey(id) })
      void qc.invalidateQueries({ queryKey: STATE_KEY })
    },
    onError: (err) => notify({ kind: 'err', text: errorText(err) }),
  })

  const usage = stateQuery.data?.usage
  const limits = stateQuery.data?.settings

  return (
    <aside
      className={`mrd-glass min-h-0 flex-col rounded-[22px] max-lg:!bg-[var(--mrd-bg-popover)] lg:static lg:flex ${
        open ? 'absolute inset-0 z-20 flex' : 'hidden'
      }`}
    >
      <div className="flex items-center gap-2 p-2.5">
        <Button variant="tonal" className="flex-1" onClick={onCreate} disabled={creating}>
          <PlusIcon size={14} />
          新对话
        </Button>
        <Button variant="ghost" size="icon-sm" className="lg:hidden" onClick={onClose} aria-label="关闭">
          <XIcon size={16} />
        </Button>
      </div>
      <ul className="min-h-0 flex-1 space-y-0.5 overflow-y-auto px-2 pb-2">
        {loading && <li className="px-3 py-2 text-xs" style={{ color: 'var(--mrd-text-tertiary)' }}>正在读取…</li>}
        {sessions.map((s) => {
          const on = s.id === activeId
          return (
            <li key={s.id}>
              {editing === s.id ? (
                <form
                  className="flex items-center gap-1 rounded-xl px-2 py-1.5"
                  style={{ backgroundColor: 'var(--mrd-bg-subtle)' }}
                  onSubmit={(e) => {
                    e.preventDefault()
                    if (draft.trim()) rename.mutate({ id: s.id, title: draft.trim() })
                  }}
                >
                  <input
                    autoFocus
                    value={draft}
                    onChange={(e) => setDraft(e.target.value)}
                    onKeyDown={(e) => e.key === 'Escape' && setEditing(null)}
                    className="mrd-input mrd-input-sm min-w-0 flex-1"
                    maxLength={60}
                  />
                  <Button variant="ghost" size="icon-sm" type="submit" aria-label="保存名称">
                    <CheckIcon size={14} />
                  </Button>
                </form>
              ) : (
                <div
                  role="button"
                  tabIndex={0}
                  onClick={() => onPick(s.id)}
                  onKeyDown={(e) => e.key === 'Enter' && onPick(s.id)}
                  className="group flex cursor-pointer items-center gap-2 rounded-xl px-3 py-2 transition-colors hover:bg-black/5 dark:hover:bg-white/5"
                  style={on ? { backgroundColor: 'var(--mrd-accent-soft)' } : undefined}
                >
                  <div className="min-w-0 flex-1">
                    <p className="truncate text-[13px] font-medium" style={on ? { color: 'var(--mrd-accent)' } : undefined}>
                      {s.title || '新对话'}
                    </p>
                    <p className="text-[10.5px]" style={{ color: 'var(--mrd-text-tertiary)' }}>
                      {formatRelativeTime(s.updated_at, 7)}
                    </p>
                  </div>
                  {s.running && <RunningDot />}
                  <div className={`hidden items-center gap-0.5 group-hover:flex ${on ? '[@media(hover:none)]:flex' : ''}`}>
                    <IconButton label="在新窗口打开" onClick={() => openPopup(s.id)}>
                      <ExternalLinkIcon size={13} />
                    </IconButton>
                    <IconButton
                      label="重命名"
                      onClick={() => {
                        setDraft(s.title)
                        setEditing(s.id)
                      }}
                    >
                      <EditIcon size={13} />
                    </IconButton>
                    <IconButton label="删除" onClick={() => remove.mutate(s.id)}>
                      <TrashIcon size={13} />
                    </IconButton>
                  </div>
                </div>
              )}
            </li>
          )
        })}
      </ul>
      <div className="border-t px-3 py-2" style={{ borderColor: 'var(--mrd-border-subtle)' }}>
        <div className="flex items-center justify-between gap-2 text-[11px]" style={{ color: 'var(--mrd-text-tertiary)' }}>
          <span className="truncate">
            {usage && limits
              ? `${formatBytes(usage.bytes)} · ${usage.sessions}/${limits.max_sessions} · 保留 ${limits.retention_days} 天`
              : '…'}
          </span>
          <IconButton label="存储上限" onClick={() => setShowSettings((v) => !v)}>
            <SettingsIcon size={13} />
          </IconButton>
        </div>
        {showSettings && limits && (
          <LimitsForm
            limits={limits}
            onDone={() => setShowSettings(false)}
          />
        )}
      </div>
    </aside>
  )
}

function IconButton({ label, onClick, children }: { label: string; onClick: () => void; children: ReactNode }) {
  return (
    <Button
      variant="ghost"
      size="icon-sm"
      title={label}
      aria-label={label}
      onClick={(e) => {
        e.stopPropagation()
        onClick()
      }}
    >
      {children}
    </Button>
  )
}

function LimitsForm({
  limits,
  onDone,
}: {
  limits: AssistantSettings
  onDone: () => void
}) {
  const qc = useQueryClient()
  const [form, setForm] = useState(limits)
  const save = useMutation({
    mutationFn: updateAssistantSettings,
    onSuccess: (state) => {
      qc.setQueryData(STATE_KEY, state)
      void qc.invalidateQueries({ queryKey: SESSIONS_KEY })
      onDone()
    },
    onError: (err) => notify({ kind: 'err', text: errorText(err) }),
  })
  const field = (key: keyof AssistantSettings, label: string, min: number, max: number) => (
    <label className="flex items-center justify-between gap-2 text-[11.5px]">
      <span style={{ color: 'var(--mrd-text-secondary)' }}>{label}</span>
      <input
        type="number"
        min={min}
        max={max}
        value={form[key]}
        onChange={(e) => setForm({ ...form, [key]: Number(e.target.value) })}
        className="mrd-input mrd-input-sm w-20 text-right"
      />
    </label>
  )
  return (
    <form
      className="mt-2 space-y-1.5"
      onSubmit={(e) => {
        e.preventDefault()
        save.mutate(form)
      }}
    >
      {field('retention_days', '闲置多少天后清理', 1, 365)}
      {field('max_sessions', '最多保留会话', 1, 500)}
      {field('max_messages', '每个会话最多消息', 20, 1000)}
      <button
        type="submit"
        disabled={save.isPending}
        className="w-full cursor-pointer rounded-xl px-3 py-1.5 text-xs font-semibold disabled:opacity-50"
        style={{ backgroundColor: 'var(--mrd-accent)', color: '#fff' }}
      >
        {save.isPending ? '正在保存…' : '保存并立即清理'}
      </button>
    </form>
  )
}

const QUICK: { label: string; text: string; ai?: boolean }[] = [
  { label: '处理求片', text: '/requests' },
  { label: '最近入库', text: '/recent' },
  { label: '下载任务', text: '/tasks' },
  { label: '排查日志', text: '帮我看看最近的日志和失败任务，有没有需要处理的问题？', ai: true },
  { label: '帮助', text: '/help' },
]

function ChatPane({
  session,
  aiModel,
  ensureSession,
  compact,
}: {
  session?: AssistantSession
  aiModel: string | null
  ensureSession: () => Promise<string>
  compact?: boolean
}) {
  const qc = useQueryClient()
  const id = session?.id
  const messagesQuery = useQuery({
    queryKey: messagesKey(id ?? ''),
    queryFn: () => listAssistantMessages(id ?? ''),
    enabled: Boolean(id),
    retry: (n, err) => !(err instanceof ApiClientError && err.status === 404) && n < 2,
  })
  // A session removed by the cleanup (or in another window) disappears from the list.
  useEffect(() => {
    const err = messagesQuery.error
    if (id && err instanceof ApiClientError && err.status === 404) {
      qc.setQueryData<AssistantSession[]>(SESSIONS_KEY, (prev) => prev?.filter((s) => s.id !== id))
      qc.removeQueries({ queryKey: messagesKey(id) })
    }
  }, [messagesQuery.error, id, qc])
  const messages = messagesQuery.data?.messages ?? []
  const running = session?.running ?? false
  const [text, setText] = useState('')
  const scroller = useRef<HTMLDivElement>(null)
  const pinned = useRef(true)
  const inputRef = useRef<HTMLTextAreaElement>(null)

  const last = messages[messages.length - 1]
  useLayoutEffect(() => {
    const el = scroller.current
    if (el && pinned.current) el.scrollTop = el.scrollHeight
  }, [messages.length, last?.content, last?.status])

  const send = useMutation({
    mutationFn: async (body: string) => {
      const sid = await ensureSession()
      return sendAssistantMessage(sid, body)
    },
    onSuccess: (msg) => {
      upsertMessage(qc, msg)
      pinned.current = true
    },
    onError: (err) => notify({ kind: 'err', text: errorText(err) }),
  })
  const press = useMutation({
    mutationFn: ({ messageId, index }: { messageId: string; index: number }) =>
      pressAssistantButton(id ?? '', messageId, index),
    onSuccess: () => {
      pinned.current = true
    },
    onError: (err) => notify({ kind: 'err', text: errorText(err) }),
  })
  const stop = useMutation({
    mutationFn: () => stopAssistantTurn(id ?? ''),
    onError: (err) => notify({ kind: 'err', text: errorText(err) }),
  })
  const older = useMutation({
    mutationFn: () => listAssistantMessages(id ?? '', messages[0]?.id),
    onSuccess: (page) => {
      pinned.current = false
      qc.setQueryData<AssistantMessagesPage>(messagesKey(id ?? ''), (prev) =>
        prev ? { messages: [...page.messages, ...prev.messages], has_more: page.has_more } : prev,
      )
    },
  })

  const busy = running || send.isPending
  const submit = (body: string) => {
    const clean = body.trim()
    if (!clean || busy) return
    setText('')
    send.mutate(clean)
  }
  const onSubmit = (e: FormEvent) => {
    e.preventDefault()
    submit(text)
  }
  const onKeyDown = (e: KeyboardEvent<HTMLTextAreaElement>) => {
    if (e.key === 'Enter' && !e.shiftKey && !e.nativeEvent.isComposing) {
      e.preventDefault()
      submit(text)
    }
  }

  useEffect(() => {
    const el = inputRef.current
    if (!el) return
    el.style.height = 'auto'
    el.style.height = `${Math.min(el.scrollHeight, 180)}px`
  }, [text])

  const empty = messages.length === 0 && !messagesQuery.isLoading

  return (
    <>
      <div
        ref={scroller}
        onScroll={(e) => {
          const el = e.currentTarget
          pinned.current = el.scrollHeight - el.scrollTop - el.clientHeight < 80
        }}
        className={`min-h-0 flex-1 overflow-y-auto ${compact ? 'px-3 py-3' : 'px-3 py-3 sm:px-6 sm:py-4'}`}
      >
        {messagesQuery.data?.has_more && (
          <div className="mb-3 flex justify-center">
            <Button size="sm" onClick={() => older.mutate()} disabled={older.isPending}>
              {older.isPending ? '正在读取…' : '更早的消息'}
            </Button>
          </div>
        )}
        {empty ? (
          <div className="flex h-full flex-col items-center justify-center gap-3 text-center">
            <span className="flex size-12 items-center justify-center rounded-2xl" style={{ backgroundColor: 'var(--mrd-accent-soft)', color: 'var(--mrd-accent)' }}>
              <MessageIcon size={22} />
            </span>
            <p className="max-w-sm text-[13px] leading-relaxed" style={{ color: 'var(--mrd-text-secondary)' }}>
              {aiModel
                ? '粘贴网盘分享链接、磁力或 ed2k 直接入库，或者问我任何关于 Meridian 的问题。'
                : '粘贴网盘分享链接、磁力或 ed2k 直接入库，输入片名搜索影片。'}
            </p>
          </div>
        ) : (
          <div className="mx-auto flex max-w-3xl flex-col gap-3.5">
            {messages.map((m) => (
              <MessageItem
                key={m.id}
                message={m}
                disabled={busy || press.isPending}
                onPress={(index) => press.mutate({ messageId: m.id, index })}
              />
            ))}
            {running && last?.role === 'user' && (
              <div className="flex items-center gap-2 text-xs" style={{ color: 'var(--mrd-text-tertiary)' }}>
                <RunningDot />
                正在处理…
              </div>
            )}
          </div>
        )}
      </div>

      <form onSubmit={onSubmit} className={`shrink-0 ${compact ? 'px-2.5 pb-2.5' : 'px-3 pb-3 sm:px-6 sm:pb-4'}`}>
        <div className="mx-auto max-w-3xl">
          <div className="mb-2 flex flex-wrap gap-1.5">
            {QUICK.filter((q) => !q.ai || aiModel).map((q) => (
              <Button size="sm" key={q.label} disabled={busy} onClick={() => submit(q.text)}>
                {q.label}
              </Button>
            ))}
          </div>
          <div
            className="flex items-end gap-2 rounded-[18px] border p-1.5 pl-3.5 transition-shadow focus-within:shadow-[0_0_0_3px_var(--mrd-accent-soft)]"
            style={{ borderColor: 'var(--mrd-border-subtle)', backgroundColor: 'var(--mrd-bg-elevated)' }}
          >
            <textarea
              ref={inputRef}
              rows={1}
              value={text}
              onChange={(e) => setText(e.target.value)}
              onKeyDown={onKeyDown}
              maxLength={8000}
              placeholder={aiModel ? '提问、片名、网盘分享链接或磁力链' : '片名、网盘分享链接或磁力链'}
              className="max-h-44 min-h-[2.25rem] min-w-0 flex-1 resize-none bg-transparent py-2 text-[16px] leading-snug placeholder:text-[14px] sm:text-[14px] outline-none placeholder:text-[var(--mrd-text-tertiary)]"
            />
            {running ? (
              <button
                type="button"
                onClick={() => stop.mutate()}
                className="flex size-9 shrink-0 cursor-pointer items-center justify-center rounded-full"
                style={{ backgroundColor: 'var(--mrd-text-primary)', color: 'var(--mrd-bg-canvas)' }}
                aria-label="停止"
                title="停止"
              >
                <StopIcon />
              </button>
            ) : (
              <button
                type="submit"
                disabled={!text.trim() || busy}
                className="flex size-9 shrink-0 cursor-pointer items-center justify-center rounded-full transition-opacity disabled:cursor-default disabled:opacity-35"
                style={{ backgroundColor: 'var(--mrd-accent)', color: '#fff' }}
                aria-label="发送"
                title="发送"
              >
                <ArrowUpIcon size={16} />
              </button>
            )}
          </div>
        </div>
      </form>
    </>
  )
}

function MessageItem({
  message: m,
  disabled,
  onPress,
}: {
  message: AssistantMessage
  disabled: boolean
  onPress: (index: number) => void
}) {
  if (m.role === 'user') {
    return (
      <div className="flex justify-end">
        <div
          className="max-w-[85%] whitespace-pre-wrap rounded-[18px] rounded-br-md px-3.5 py-2 text-[14px] leading-relaxed wrap-anywhere"
          style={{ backgroundColor: 'var(--mrd-accent)', color: '#fff' }}
        >
          {m.content}
        </div>
      </div>
    )
  }
  let flat = 0
  return (
    <div className="flex max-w-full flex-col items-start gap-2 text-[14px] leading-relaxed">
      {m.meta?.label && (
        <p className="text-[11.5px] font-medium" style={{ color: 'var(--mrd-accent)' }}>
          {m.meta.label}
        </p>
      )}
      {m.card && m.content.includes('<table') ? (
        <article className="mrd-surface w-full max-w-md overflow-hidden rounded-[18px]">
          <CardImage card={m.card} />
          <div className="p-3.5 text-[13px]">
            <BotHtml html={m.content} />
          </div>
        </article>
      ) : m.card ? (
        <TitleCard card={m.card} />
      ) : m.format === 'markdown' ? (
        <div className="min-w-0 max-w-full">
          <Markdown text={m.content} />
          {m.status === 'streaming' && <span className="ml-0.5 inline-block h-4 w-1.5 animate-pulse rounded-sm align-middle" style={{ backgroundColor: 'var(--mrd-accent)' }} />}
        </div>
      ) : (
        <div className="mrd-surface max-w-full rounded-[18px] rounded-bl-md px-3.5 py-2.5 text-[13.5px]">
          <BotHtml html={m.content} />
        </div>
      )}
      {m.status === 'error' && (
        <p className="text-[11.5px]" style={{ color: 'var(--mrd-danger)' }}>回复中断</p>
      )}
      {m.meta?.read && m.meta.read.length > 0 && (
        <p className="text-[11px]" style={{ color: 'var(--mrd-text-tertiary)' }}>
          已读取 {m.meta.read.join(' · ')}
        </p>
      )}
      {m.buttons.length > 0 && (
        <div className="flex max-w-full flex-col gap-1.5">
          {m.buttons.map((row, r) => (
            <div key={r} className="flex flex-wrap gap-1.5">
              {row.map((b) => {
                const index = flat++
                const numeric = /^(✅ )?\d+$/.test(b.label)
                const ticked = numeric && b.label.startsWith('✅')
                return (
                  <button
                    key={index}
                    type="button"
                    disabled={disabled || b.used}
                    onClick={() => onPress(index)}
                    className={`max-w-full cursor-pointer truncate rounded-full border text-[12.5px] font-medium transition-colors hover:bg-black/5 disabled:cursor-default disabled:opacity-45 dark:hover:bg-white/10 ${numeric ? 'min-w-9 px-2.5 py-1' : 'px-3 py-1.5'}`}
                    aria-pressed={numeric ? ticked : undefined}
                    style={
                      ticked
                        ? { borderColor: 'var(--mrd-accent)', backgroundColor: 'var(--mrd-accent-soft)', color: 'var(--mrd-accent)' }
                        : { borderColor: 'var(--mrd-border-strong)', color: 'var(--mrd-text-primary)' }
                    }
                  >
                    {b.used ? `${b.label} ✓` : ticked ? b.label.slice(2) : b.label}
                  </button>
                )
              })}
            </div>
          ))}
        </div>
      )}
    </div>
  )
}

function CardImage({ card }: { card: AssistantCard }) {
  const image = mediaImageUrl(card.image_id, 720) ?? card.image_url
  return image ? (
    <img src={image} alt="" loading="lazy" className="aspect-video w-full object-cover" referrerPolicy="no-referrer" />
  ) : null
}

function TitleCard({ card }: { card: AssistantCard }) {
  const tmdbHref = card.tmdb_id ? tmdbUrl(card.kind, card.tmdb_id) : null
  return (
    <article className="mrd-surface w-full max-w-md overflow-hidden rounded-[18px]">
      <CardImage card={card} />
      <div className="space-y-1.5 p-3.5">
        <div>
          <p className="text-[15px] font-semibold leading-snug">
            {card.title}
            {card.year && <span className="font-normal" style={{ color: 'var(--mrd-text-tertiary)' }}> ({card.year})</span>}
          </p>
          {card.original_title && (
            <p className="text-[12px]" style={{ color: 'var(--mrd-text-tertiary)' }}>{card.original_title}</p>
          )}
        </div>
        <div className="flex flex-wrap items-center gap-x-2.5 gap-y-1 text-[12px]" style={{ color: 'var(--mrd-text-secondary)' }}>
          {card.rating != null && (
            <span className="inline-flex items-center gap-0.5">
              <StarIcon size={12} style={{ color: 'var(--mrd-warning)' }} />
              {card.rating.toFixed(1)}
            </span>
          )}
          {tmdbHref && (
            <a href={tmdbHref} target="_blank" rel="noreferrer" className="underline decoration-dotted underline-offset-2">
              TMDB {card.tmdb_id}
            </a>
          )}
          {card.genres.length > 0 && <span>{card.genres.join(' / ')}</span>}
          {card.ingest && (
            <span className="rounded-full px-1.5 py-px text-[11px]" style={{ backgroundColor: 'var(--mrd-success-soft)', color: 'var(--mrd-success)' }}>
              {card.ingest}
            </span>
          )}
        </div>
        {card.overview && (
          <p className="line-clamp-4 text-[12.5px] leading-relaxed" style={{ color: 'var(--mrd-text-secondary)' }}>
            {card.overview}
          </p>
        )}
      </div>
    </article>
  )
}
