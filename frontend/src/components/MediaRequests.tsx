import { useEffect, useState, type ReactNode } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import { Button } from './Button'
import { Dialog } from './Dialog'
import { GlassSelect } from './GlassSelect'
import { FilmIcon, SearchIcon } from './Icons'
import { ShareReceiveModal } from './ShareReceiveModal'
import { notify } from './Toaster'
import {
  createMediaRequest,
  editMediaRequest,
  fetchDiscoverCharts,
  fetchRequestLinkSource,
  fetchRequestSeasons,
  fetchUsers,
  formatRelativeTime,
  sendRequestLink,
  type DiscoverChartItem,
  type MediaRequest,
  type RequestStatus,
} from '../lib/api'
import { errorText, mediaKindLabel } from '../lib/format'

export function seasonName(season: number) {
  return season === 0 ? '特别篇' : `第 ${season} 季`
}

/** `《片名》第 2 季` */
export function requestLabel(r: { title: string; season: number | null }) {
  return `《${r.title}》${r.season === null ? '' : seasonName(r.season)}`
}

const STATUS: Record<RequestStatus, { label: string; color: string; bg: string }> = {
  pending: { label: '待处理', color: 'var(--mrd-warning)', bg: 'var(--mrd-warning-soft)' },
  approved: { label: '获取中', color: 'var(--mrd-accent)', bg: 'var(--mrd-accent-soft)' },
  fulfilled: { label: '已入库', color: 'var(--mrd-success)', bg: 'var(--mrd-success-soft)' },
  rejected: { label: '已拒绝', color: 'var(--mrd-danger)', bg: 'var(--mrd-danger-soft)' },
}

function Poster({ url, className }: { url: string | null; className: string }) {
  return (
    <div className={`shrink-0 overflow-hidden rounded-xl ${className}`} style={{ backgroundColor: 'var(--mrd-bg-subtle)' }}>
      {url ? (
        <img src={url} alt="" loading="lazy" decoding="async" className="h-full w-full object-cover" />
      ) : (
        <div className="flex h-full items-center justify-center opacity-40">
          <FilmIcon size={20} />
        </div>
      )}
    </div>
  )
}

/** One request; `actions` is what the viewer can do with it. */
export function RequestCard({ request: r, showRequester, actions }: { request: MediaRequest; showRequester?: boolean; actions?: ReactNode }) {
  const status = STATUS[r.status]
  const progress = r.status === 'approved' ? (r.activity ?? r.search_note) : null
  return (
    <article className="mrd-surface flex gap-4 rounded-[22px] p-4">
      <Poster url={r.poster_url} className="h-30 w-20" />
      <div className="flex min-w-0 flex-1 flex-col">
        <div className="flex items-start gap-2">
          <h3 className="min-w-0 flex-1 text-sm font-semibold wrap-anywhere">
            {r.media_item_id ? (
              <Link to="/cinema/item/$itemId" params={{ itemId: r.media_item_id }} className="hover:underline">
                {r.title}
              </Link>
            ) : (
              r.title
            )}
          </h3>
          <span
            className="shrink-0 rounded-full px-2.5 py-0.5 text-[11px] font-medium"
            style={{ backgroundColor: status.bg, color: status.color }}
          >
            {status.label}
          </span>
        </div>
        <p className="mt-0.5 text-[11px]" style={{ color: 'var(--mrd-text-tertiary)' }}>
          {[r.release_year, r.season === null ? mediaKindLabel(r.media_kind) : seasonName(r.season)].filter(Boolean).join(' · ')}
        </p>
        <p className="mt-1.5 text-xs" style={{ color: 'var(--mrd-text-secondary)' }}>
          {showRequester ? <span className="font-medium">{r.requester_username}</span> : null}
          {showRequester ? ' · ' : ''}
          {formatRelativeTime(r.created_at)}
        </p>
        {r.note ? <p className="mt-1 text-xs wrap-anywhere">{r.note}</p> : null}
        {r.reply ? (
          <p className="mt-1.5 rounded-xl px-2.5 py-1.5 text-xs wrap-anywhere" style={{ backgroundColor: 'var(--mrd-bg-subtle)' }}>
            {r.reply}
          </p>
        ) : null}
        {progress ? (
          <p className="mt-1 text-[11px]" style={{ color: 'var(--mrd-text-secondary)' }}>
            {progress}
          </p>
        ) : null}
        {r.spent.length > 0 ? (
          <p className="mt-1 text-[11px]" style={{ color: 'var(--mrd-warning)' }}>
            {r.spent.map((s) => `${s.channel} ${s.points} ${s.unit}`).join(' · ')}
          </p>
        ) : null}
        {actions ? <div className="mt-auto flex flex-wrap items-center gap-2 pt-3">{actions}</div> : null}
      </div>
    </article>
  )
}

function SeasonChips({
  tmdbId,
  taken,
  value,
  onChange,
}: {
  tmdbId: number
  /** Asked for already. */
  taken: number[]
  value: number[] | null
  onChange: (seasons: number[]) => void
}) {
  const query = useQuery({
    queryKey: ['requests', 'seasons', tmdbId],
    queryFn: () => fetchRequestSeasons(tmdbId),
    staleTime: 5 * 60_000,
  })
  const open = query.data?.filter((s) => s.held < s.episodes && !taken.includes(s.season))
  const only = value === null && open?.length === 1 ? open[0].season : null
  useEffect(() => {
    if (only !== null) onChange([only])
  }, [only, onChange])
  if (query.isError) {
    return (
      <p className="text-xs" style={{ color: 'var(--mrd-danger)' }}>
        {errorText(query.error, '读取季列表失败')}
      </p>
    )
  }
  if (!query.data) return <div className="h-9 animate-pulse rounded-xl" style={{ backgroundColor: 'var(--mrd-bg-subtle)' }} />
  const chosen = value ?? []
  return (
    <div className="flex flex-wrap gap-2" role="group" aria-label="季">
      {query.data.map((s) => {
        const done = s.held >= s.episodes
        const disabled = done || taken.includes(s.season)
        const active = chosen.includes(s.season)
        return (
          <button
            key={s.season}
            type="button"
            aria-pressed={active}
            disabled={disabled}
            onClick={() => onChange(active ? chosen.filter((n) => n !== s.season) : [...chosen, s.season])}
            className="cursor-pointer rounded-xl border px-3 py-1.5 text-xs font-medium disabled:cursor-default disabled:opacity-45"
            style={{
              borderColor: active ? 'var(--mrd-accent)' : 'var(--mrd-border-subtle)',
              backgroundColor: active ? 'var(--mrd-accent-soft)' : 'var(--mrd-bg-subtle)',
              color: active ? 'var(--mrd-accent)' : undefined,
            }}
          >
            {seasonName(s.season)}
            <span className="ml-1.5 font-normal opacity-65">
              {done ? '已在库' : taken.includes(s.season) ? '已求片' : s.held > 0 ? `${s.held}/${s.episodes} 集` : `${s.episodes} 集`}
            </span>
          </button>
        )
      })}
    </div>
  )
}

const NOTE_MAX = 500

function NoteField({ value, onChange, label = '附言' }: { value: string; onChange: (v: string) => void; label?: string }) {
  return (
    <textarea
      value={value}
      onChange={(e) => onChange(e.target.value)}
      rows={2}
      maxLength={NOTE_MAX}
      aria-label={label}
      placeholder={label}
      className="mrd-input resize-none"
    />
  )
}

type AskedTitle = Pick<
  DiscoverChartItem,
  'tmdb_id' | 'media_kind' | 'title' | 'release_year' | 'poster_url' | 'requested_seasons'
>

/** Files a request. Without `item` the title is looked up first; `forOthers` lets an administrator choose who asks. */
export function RequestDialog({ item, forOthers = false, onClose }: { item?: AskedTitle; forOthers?: boolean; onClose: () => void }) {
  const queryClient = useQueryClient()
  const [title, setTitle] = useState<AskedTitle | null>(item ?? null)
  const [seasons, setSeasons] = useState<number[] | null>(null)
  const [note, setNote] = useState('')
  const [requester, setRequester] = useState('')
  const users = useQuery({ queryKey: ['users'], queryFn: fetchUsers, enabled: forOthers })
  const isSeries = title !== null && title.media_kind !== 'movie'

  const send = useMutation({
    mutationFn: (t: AskedTitle) =>
      createMediaRequest({
        tmdb_id: t.tmdb_id,
        media_kind: t.media_kind,
        seasons: isSeries ? (seasons ?? []) : [],
        note: note.trim() || null,
        requester_id: requester || undefined,
      }),
    onSuccess: (created) => {
      notify({ kind: 'ok', text: `已提交《${created[0].title}》的求片` })
      void queryClient.invalidateQueries({ queryKey: ['requests'] })
      void queryClient.invalidateQueries({ queryKey: ['discover', 'charts'] })
      onClose()
    },
  })

  return (
    <Dialog
      onClose={onClose}
      leading={title ? <Poster url={title.poster_url} className="h-14 w-10 !rounded-lg" /> : undefined}
      title={title ? title.title : '新增求片'}
      subtitle={title ? [title.release_year, mediaKindLabel(title.media_kind)].filter(Boolean).join(' · ') : undefined}
      footer={
        title ? (
          <>
            {item ? null : (
              <Button
                className="mr-auto"
                onClick={() => {
                  setTitle(null)
                  setSeasons(null)
                  send.reset()
                }}
              >
                重新选片
              </Button>
            )}
            <Button variant="primary" disabled={send.isPending || (isSeries && !seasons?.length)} onClick={() => send.mutate(title)}>
              {send.isPending ? '提交中…' : '提交求片'}
            </Button>
          </>
        ) : null
      }
    >
      {title ? (
        <div className="space-y-3">
          {isSeries ? (
            <SeasonChips tmdbId={title.tmdb_id} taken={title.requested_seasons} value={seasons} onChange={setSeasons} />
          ) : null}
          {forOthers && users.data ? (
            <GlassSelect
              ariaLabel="求片人"
              placeholder="我自己"
              value={requester}
              onChange={setRequester}
              options={[
                { value: '', label: '我自己' },
                ...users.data.filter((u) => u.role !== 'super_admin').map((u) => ({ value: u.id, label: u.username })),
              ]}
            />
          ) : null}
          <NoteField value={note} onChange={setNote} />
          {send.isError ? (
            <p role="alert" className="text-xs" style={{ color: 'var(--mrd-danger)' }}>
              {errorText(send.error, '提交失败')}
            </p>
          ) : null}
        </div>
      ) : (
        <TitlePicker onPick={(t) => setTitle(forOthers ? { ...t, requested_seasons: [] } : t)} />
      )}
    </Dialog>
  )
}

function TitlePicker({ onPick }: { onPick: (title: DiscoverChartItem) => void }) {
  const [input, setInput] = useState('')
  const [q, setQ] = useState('')
  const found = useQuery({
    queryKey: ['discover', 'charts', { q }, 1, undefined],
    queryFn: () => fetchDiscoverCharts({ q, page: 1 }),
    enabled: q !== '',
  })
  const items = (found.data?.items ?? []).filter((i) => i.tmdb_id && ['movie', 'tv', 'anime'].includes(i.media_kind))
  return (
    <div className="space-y-3">
      <form
        className="flex gap-2"
        onSubmit={(e) => {
          e.preventDefault()
          setQ(input.trim())
        }}
      >
        <input
          autoFocus
          type="search"
          value={input}
          onChange={(e) => setInput(e.target.value)}
          aria-label="片名"
          placeholder="片名"
          className="mrd-input min-w-0 flex-1 !py-1.5 !text-xs"
        />
        <Button type="submit" variant="primary" disabled={!input.trim() || found.isFetching}>
          <SearchIcon size={14} />
          <span>{found.isFetching ? '搜索中…' : '搜索'}</span>
        </Button>
      </form>
      {found.isError || (found.data && items.length === 0) ? (
        <p className="py-6 text-center text-xs" style={{ color: 'var(--mrd-text-tertiary)' }}>
          {found.isError ? errorText(found.error, '搜索失败') : (found.data?.message ?? '没有找到')}
        </p>
      ) : null}
      <ul className="-mx-2">
        {items.map((i) => (
          <li key={`${i.media_kind}-${i.tmdb_id}`}>
            <button
              type="button"
              onClick={() => onPick(i)}
              className="flex w-full cursor-pointer items-center gap-3 rounded-xl p-2 text-left hover:bg-[var(--mrd-bg-subtle)]"
            >
              <Poster url={i.poster_url} className="h-14 w-10 !rounded-lg" />
              <span className="min-w-0 flex-1">
                <span className="block truncate text-sm font-medium">{i.title}</span>
                <span className="block truncate text-[11px]" style={{ color: 'var(--mrd-text-tertiary)' }}>
                  {[i.release_year, mediaKindLabel(i.media_kind), i.in_library ? '已在库' : null].filter(Boolean).join(' · ')}
                </span>
              </span>
            </button>
          </li>
        ))}
      </ul>
    </div>
  )
}

/** Changes the season and the texts; the reply only for administrators. */
export function EditRequestDialog({ request, admin = false, onClose }: { request: MediaRequest; admin?: boolean; onClose: () => void }) {
  const queryClient = useQueryClient()
  const [season, setSeason] = useState(request.season)
  const [note, setNote] = useState(request.note ?? '')
  const [reply, setReply] = useState(request.reply ?? '')
  const canChangeSeason = request.media_kind !== 'movie' && request.subscription_id === null && request.status === 'pending'
  const save = useMutation({
    mutationFn: () =>
      editMediaRequest(request.id, {
        season: canChangeSeason && season !== null ? season : undefined,
        note: note.trim() || null,
        reply: admin ? reply.trim() || null : undefined,
      }),
    onSuccess: () => {
      void queryClient.invalidateQueries({ queryKey: ['requests'] })
      onClose()
    },
  })
  return (
    <Dialog
      onClose={onClose}
      title={requestLabel(request)}
      footer={
        <>
          <Button onClick={onClose}>取消</Button>
          <Button variant="primary" disabled={save.isPending} onClick={() => save.mutate()}>
            保存
          </Button>
        </>
      }
    >
      <div className="space-y-3">
        {canChangeSeason ? (
          <SeasonChips
            tmdbId={Number(request.media_external_id)}
            taken={[]}
            value={season === null ? [] : [season]}
            onChange={(next) => setSeason(next.at(-1) ?? season)}
          />
        ) : null}
        <NoteField value={note} onChange={setNote} />
        {admin ? <NoteField label="回复" value={reply} onChange={setReply} /> : null}
        {save.isError ? (
          <p role="alert" className="text-xs" style={{ color: 'var(--mrd-danger)' }}>
            {errorText(save.error, '保存失败')}
          </p>
        ) : null}
      </div>
    </Dialog>
  )
}

/** Fetches a request from a link found elsewhere: a share is opened to choose from, magnets and ed2k go to the downloader. */
export function RequestLinkDialog({ request, onClose }: { request: MediaRequest; onClose: () => void }) {
  const queryClient = useQueryClient()
  const [link, setLink] = useState('')
  const [accountId, setAccountId] = useState<string | null>(null)
  const refresh = () => void queryClient.invalidateQueries({ queryKey: ['requests'] })
  const open = useMutation({
    mutationFn: async () => {
      const source = await fetchRequestLinkSource(link)
      if (source.kind === 'share') return source.account_id
      const sent = await sendRequestLink(request.id, { link })
      notify({ kind: 'ok', text: `${requestLabel(sent)}：${sent.activity ?? '已提交'}` })
      return null
    },
    onSuccess: (share) => {
      if (share) {
        setAccountId(share)
        return
      }
      refresh()
      onClose()
    },
  })
  const submit = () => {
    if (link.trim() && !open.isPending) open.mutate()
  }

  if (accountId) {
    return (
      <ShareReceiveModal
        accountId={accountId}
        currentDir={{ cid: '0', label: '' }}
        initialLink={link.trim()}
        request={request}
        onClose={onClose}
        onReceived={refresh}
      />
    )
  }
  return (
    <Dialog
      onClose={onClose}
      title={requestLabel(request)}
      footer={
        <Button variant="primary" disabled={!link.trim() || open.isPending} onClick={submit}>
          {open.isPending ? '正在打开…' : '打开'}
        </Button>
      }
    >
      <textarea
        autoFocus
        rows={4}
        value={link}
        onChange={(e) => setLink(e.target.value)}
        onKeyDown={(e) => {
          if (e.key === 'Enter' && !e.shiftKey && !e.nativeEvent.isComposing) {
            e.preventDefault()
            submit()
          }
        }}
        aria-label="链接"
        placeholder="网盘分享链接、磁力链或 ed2k"
        className="mrd-input resize-none"
      />
      {open.isError ? (
        <p role="alert" className="mt-2 text-xs" style={{ color: 'var(--mrd-danger)' }}>
          {errorText(open.error, '无法打开这个链接')}
        </p>
      ) : null}
    </Dialog>
  )
}
