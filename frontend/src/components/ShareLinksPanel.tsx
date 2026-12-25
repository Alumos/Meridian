import { useEffect, useState } from 'react'
import { keepPreviousData, useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Button } from './Button'
import { errorText } from '../lib/format'
import {
  SHARE_TOPICS,
  checkShare,
  convertShares,
  formatRelativeTime,
  listIngestedShares,
  purgeShares,
  shareUrl,
  subscribeServerEvents,
  type ShareKey,
  type ShareLinkRow,
  type TaskProgress,
} from '../lib/api'
import { RefreshIcon, TrashIcon } from './Icons'
import { Pager } from './Pager'

const sharesKey = ['shares', 'ingested']
const PAGE_SIZE = 20

const DAY = 86_400_000

/** `长期` / `剩 3 天` / `2027-01-05 到期`; empty while 115 has not said. */
function Expiry({ share }: { share: ShareLinkRow }) {
  if (!share.valid) return null
  if (share.long_term) return <span className="shrink-0 tabular-nums" style={{ color: 'var(--mrd-text-tertiary)' }}>长期</span>
  if (!share.expires_at) return null
  const at = new Date(share.expires_at)
  const left = at.getTime() - Date.now()
  const pad = (n: number) => String(n).padStart(2, '0')
  const date = `${at.getFullYear()}-${pad(at.getMonth() + 1)}-${pad(at.getDate())}`
  const soon = left < 3 * DAY
  const text = !soon
    ? `${date} 到期`
    : left <= 0
      ? '已到期'
      : left < DAY
        ? `剩 ${Math.max(1, Math.floor(left / 3_600_000))} 小时`
        : `剩 ${Math.floor(left / DAY)} 天`
  return (
    <span
      className="shrink-0 tabular-nums"
      title={at.toLocaleString()}
      style={{ color: soon ? 'var(--mrd-warning)' : 'var(--mrd-text-secondary)' }}
    >
      {text}
    </span>
  )
}

const keyOf = (s: ShareKey) => `${s.account_id}:${s.share_code}`

/** Every share-ingested link with its live state, recheck and cleanup. */
export function ShareLinksPanel({ enabled }: { enabled: boolean }) {
  const queryClient = useQueryClient()
  const [page, setPage] = useState(1)
  const sharesQuery = useQuery({
    queryKey: [...sharesKey, page],
    queryFn: () => listIngestedShares(page, PAGE_SIZE),
    placeholderData: keepPreviousData,
  })
  const shares = sharesQuery.data?.items ?? []
  const total = sharesQuery.data?.total ?? 0
  const expired = sharesQuery.data?.expired ?? 0
  const multiAccount = new Set(shares.map((s) => s.account_id)).size > 1

  const [patrol, setPatrol] = useState<{ id: string; progress?: TaskProgress } | null>(null)
  const [confirm, setConfirm] = useState<string | null>(null)
  const [note, setNote] = useState<{ ok: boolean; text: string } | null>(null)

  const [selected, setSelected] = useState<Map<string, ShareKey>>(new Map())
  const selectable = shares.filter((s) => s.valid)
  const pageSelected = selectable.length > 0 && selectable.every((s) => selected.has(keyOf(s)))

  function select(rows: ShareLinkRow[], on: boolean) {
    setSelected((prev) => {
      const next = new Map(prev)
      for (const s of rows) {
        if (on) next.set(keyOf(s), { account_id: s.account_id, share_code: s.share_code })
        else next.delete(keyOf(s))
      }
      return next
    })
  }

  const lastPage = Math.max(1, Math.ceil(total / PAGE_SIZE))
  useEffect(() => {
    if (sharesQuery.data && page > lastPage) setPage(lastPage)
  }, [sharesQuery.data, page, lastPage])

  useEffect(
    () =>
      subscribeServerEvents({
        onOutboxUpdated: (job) => {
          if (!SHARE_TOPICS.includes(job.topic)) return
          const active = job.status === 'pending' || job.status === 'running'
          if (job.topic === 'share.patrol') {
            setPatrol((prev) => (active ? { id: job.id, progress: prev?.id === job.id ? prev.progress : undefined } : null))
          }
          void queryClient.invalidateQueries({ queryKey: sharesKey })
        },
        onOutboxProgress: ({ id, progress }) => {
          setPatrol((prev) => (prev?.id === id ? { id, progress } : prev))
        },
      }),
    [queryClient],
  )

  const checkMutation = useMutation({
    mutationFn: checkShare,
    onMutate: () => setNote(null),
    onSuccess: () => queryClient.invalidateQueries({ queryKey: sharesKey }),
    onError: (err) => setNote({ ok: false, text: errorText(err, '复检失败') }),
  })

  const purgeMutation = useMutation({
    mutationFn: (keys: ShareKey[]) => purgeShares(keys),
    onMutate: () => setNote(null),
    onSuccess: () => {
      setConfirm(null)
      setNote({ ok: true, text: '清理已加入任务记录' })
    },
    onError: (err) => setNote({ ok: false, text: errorText(err, '清理失败') }),
  })

  const convertMutation = useMutation({
    mutationFn: () => convertShares([...selected.values()]),
    onMutate: () => setNote(null),
    onSuccess: () => {
      setSelected(new Map())
      setNote({ ok: true, text: '转存已加入任务记录' })
    },
    onError: (err) => setNote({ ok: false, text: errorText(err, '转存失败') }),
  })

  if (sharesQuery.isLoading) return null

  return (
    <section className="space-y-3">
      <div className="flex min-h-7 items-center gap-2 pl-3.5">
        {selectable.length > 0 && (
          <input
            type="checkbox"
            aria-label="全选本页"
            checked={pageSelected}
            disabled={!enabled}
            onChange={() => select(selectable, !pageSelected)}
            className="mr-1 h-4 w-4 shrink-0 cursor-pointer accent-[var(--mrd-accent)] disabled:cursor-default"
          />
        )}
        <span className="text-xs tabular-nums" style={{ color: 'var(--mrd-text-tertiary)' }}>
          {total} 个分享
          {expired > 0 && <span style={{ color: 'var(--mrd-warning)' }}> · 失效 {expired}</span>}
        </span>
        {patrol && (
          <span className="text-xs" style={{ color: 'var(--mrd-accent)' }}>
            巡检中{patrol.progress ? ` ${patrol.progress.done}/${patrol.progress.total}` : '…'}
          </span>
        )}
        <div className="ml-auto flex items-center gap-2">
          {selected.size > 0 && confirm !== 'all' && (
            <Button
              variant="primary"
              size="sm"
              disabled={!enabled || convertMutation.isPending}
              onClick={() => convertMutation.mutate()}
            >
              转存入库 {selected.size}
            </Button>
          )}
          {expired > 0 &&
            (confirm === 'all' ? (
              <ConfirmButtons
                label={`清理 ${expired} 个失效分享？`}
                pending={purgeMutation.isPending}
                onConfirm={() => purgeMutation.mutate([])}
                onCancel={() => setConfirm(null)}
              />
            ) : (
              <Button variant="danger-soft" size="sm" disabled={!enabled} onClick={() => setConfirm('all')}>
                清理失效
              </Button>
            ))}
        </div>
      </div>

      {note && (
        <p className="text-xs font-medium" style={{ color: note.ok ? 'var(--mrd-success)' : 'var(--mrd-danger)' }}>
          {note.text}
        </p>
      )}

      {total === 0 ? (
        <p className="py-6 text-center text-xs" style={{ color: 'var(--mrd-text-tertiary)' }}>
          还没有直连入库的分享
        </p>
      ) : (
        <ul
          className="divide-y rounded-2xl text-xs"
          style={{ backgroundColor: 'var(--mrd-bg-subtle)', borderColor: 'var(--mrd-border-subtle)' }}
        >
          {shares.map((share) => {
            const key = keyOf(share)
            const checking = checkMutation.isPending && checkMutation.variables && keyOf(checkMutation.variables) === key
            const status = share.valid
              ? [share.checked_at ? `${formatRelativeTime(share.checked_at)}检查` : '有效']
              : [share.last_error ?? '已失效', share.invalid_since ? `${formatRelativeTime(share.invalid_since)}起` : null]
            if (multiAccount) status.unshift(share.account_name)
            return (
              <li key={key} className="flex items-center gap-3 px-3.5 py-2.5" style={{ borderColor: 'var(--mrd-border-subtle)' }}>
                <input
                  type="checkbox"
                  aria-label={`选择 ${share.share_code}`}
                  checked={selected.has(key)}
                  disabled={!enabled || !share.valid}
                  onChange={() => select([share], !selected.has(key))}
                  className={`h-4 w-4 shrink-0 cursor-pointer accent-[var(--mrd-accent)] disabled:cursor-default ${share.valid ? '' : 'invisible'}`}
                />
                <span
                  className="h-2 w-2 shrink-0 rounded-full"
                  style={{ backgroundColor: share.valid ? 'var(--mrd-success)' : 'var(--mrd-warning)' }}
                />
                <div className="min-w-0 flex-1">
                  <a
                    href={shareUrl(share)}
                    target="_blank"
                    rel="noreferrer"
                    className="block truncate font-medium underline-offset-2 hover:underline"
                    style={{ color: 'var(--mrd-text-primary)' }}
                  >
                    115cdn.com/s/{share.share_code}
                  </a>
                  <p
                    className="truncate"
                    style={{ color: share.valid ? 'var(--mrd-text-tertiary)' : 'var(--mrd-warning)' }}
                  >
                    {status.filter(Boolean).join(' · ')}
                  </p>
                </div>
                <Expiry share={share} />
                {confirm === key ? (
                  <ConfirmButtons
                    label="删除入库？"
                    pending={purgeMutation.isPending}
                    onConfirm={() => purgeMutation.mutate([share])}
                    onCancel={() => setConfirm(null)}
                  />
                ) : (
                  <div className="flex shrink-0 items-center gap-0.5">
                    <IconButton
                      label="复检"
                      disabled={!enabled || Boolean(checking)}
                      onClick={() => checkMutation.mutate({ account_id: share.account_id, share_code: share.share_code })}
                    >
                      <RefreshIcon size={14} className={checking ? 'animate-spin' : undefined} />
                    </IconButton>
                    {!share.valid && (
                      <IconButton label="删除入库" disabled={!enabled} danger onClick={() => setConfirm(key)}>
                        <TrashIcon size={14} />
                      </IconButton>
                    )}
                  </div>
                )}
              </li>
            )
          })}
        </ul>
      )}
      <Pager page={page} pageSize={PAGE_SIZE} total={total} onChange={setPage} />
    </section>
  )
}

function IconButton({
  label,
  disabled,
  danger,
  onClick,
  children,
}: {
  label: string
  disabled?: boolean
  danger?: boolean
  onClick: () => void
  children: React.ReactNode
}) {
  return (
    <button
      type="button"
      aria-label={label}
      title={label}
      disabled={disabled}
      onClick={onClick}
      className="cursor-pointer rounded-lg p-1.5 hover:bg-black/5 disabled:cursor-default disabled:opacity-40 dark:hover:bg-white/10"
      style={{ color: danger ? 'var(--mrd-danger)' : 'var(--mrd-text-secondary)' }}
    >
      {children}
    </button>
  )
}

function ConfirmButtons({
  label,
  pending,
  onConfirm,
  onCancel,
}: {
  label: string
  pending: boolean
  onConfirm: () => void
  onCancel: () => void
}) {
  return (
    <div className="flex shrink-0 items-center gap-1.5 text-xs">
      <span style={{ color: 'var(--mrd-text-secondary)' }}>{label}</span>
      <Button variant="danger" size="sm" disabled={pending} onClick={onConfirm}>
        确认
      </Button>
      <button
        type="button"
        onClick={onCancel}
        className="cursor-pointer rounded-full px-2.5 py-1 font-medium"
        style={{ color: 'var(--mrd-text-secondary)' }}
      >
        取消
      </button>
    </div>
  )
}
