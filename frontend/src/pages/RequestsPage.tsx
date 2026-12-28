import { useEffect, useState } from 'react'
import { keepPreviousData, useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { AnimatePresence } from 'motion/react'
import { AppShell } from '../components/AppShell'
import { Button } from '../components/Button'
import { ConfirmDialog, Dialog } from '../components/Dialog'
import { CheckIcon, EditIcon, LinkIcon, PlusIcon, SearchIcon, TrashIcon } from '../components/Icons'
import {
  EditRequestDialog,
  RequestCard,
  RequestDialog,
  RequestLinkDialog,
  requestLabel,
} from '../components/MediaRequests'
import { Pager } from '../components/Pager'
import { ResourceChannelsButton } from '../components/ResourceChannels'
import { ResourceSearchModal } from '../components/ResourceSearchModal'
import { Segmented } from '../components/Segmented'
import { notify } from '../components/Toaster'
import {
  approveMediaRequest,
  decideMediaRequest,
  deleteMediaRequest,
  fetchMediaRequests,
  subscribeServerEvents,
  type MediaRequest,
  type RequestStatus,
  type SessionUserInfo,
} from '../lib/api'
import { errorText } from '../lib/format'

const PAGE_SIZE = 20
type Filter = RequestStatus | 'all'
type Open = { kind: 'edit' | 'link' | 'search' | 'reject' | 'delete'; request: MediaRequest } | { kind: 'new' }

export function RequestsPage({ user }: { user: SessionUserInfo }) {
  const queryClient = useQueryClient()
  const [filter, setFilter] = useState<Filter>('pending')
  const [page, setPage] = useState(1)
  const [open, setOpen] = useState<Open | null>(null)
  const query = useQuery({
    queryKey: ['requests', 'list', filter, page],
    queryFn: () => fetchMediaRequests({ page, pageSize: PAGE_SIZE, status: filter === 'all' ? undefined : filter }),
    placeholderData: keepPreviousData,
  })
  const { items = [], counts, total = 0 } = query.data ?? {}
  const refresh = () => {
    void queryClient.invalidateQueries({ queryKey: ['requests'] })
    void queryClient.invalidateQueries({ queryKey: ['discover', 'subscriptions'] })
  }

  useEffect(() => {
    const changed = () => void queryClient.invalidateQueries({ queryKey: ['requests'] })
    return subscribeServerEvents({
      onRequestUpdated: changed,
      onSubscriptionUpdated: changed,
      onAcquisitionUpdated: changed,
      onResync: changed,
    })
  }, [queryClient])

  // Deciding on the last request of the last page leaves it empty.
  const pages = Math.max(1, Math.ceil(total / PAGE_SIZE))
  if (query.data && !query.isPlaceholderData && page > pages) setPage(pages)

  const act = useMutation({
    mutationFn: ({ run }: { id: string; run: () => Promise<unknown>; done: string }) => run(),
    onSuccess: (_, { done }) => {
      notify({ kind: 'ok', text: done })
      setOpen(null)
    },
    onError: (err) => notify({ kind: 'err', text: errorText(err, '操作失败') }),
    onSettled: refresh,
  })
  const approve = (r: MediaRequest) =>
    act.mutate({
      id: r.id,
      run: () => approveMediaRequest(r.id),
      done: `已同意${requestLabel(r)}，正在找资源`,
    })

  const actions = (r: MediaRequest) => {
    const busy = act.isPending && act.variables.id === r.id
    return (
      <>
        {r.status === 'pending' || r.status === 'rejected' ? (
          <Button size="sm" variant="primary" disabled={busy} onClick={() => approve(r)}>
            <CheckIcon size={13} />
            <span>同意</span>
          </Button>
        ) : null}
        {r.status === 'pending' ? (
          <Button size="sm" variant="danger-soft" disabled={busy} onClick={() => setOpen({ kind: 'reject', request: r })}>
            拒绝
          </Button>
        ) : null}
        {r.status !== 'fulfilled' ? (
          <>
            <Button size="sm" variant="tonal" onClick={() => setOpen({ kind: 'search', request: r })}>
              <SearchIcon size={13} />
              <span>选资源</span>
            </Button>
            <Button size="sm" variant="tonal" onClick={() => setOpen({ kind: 'link', request: r })}>
              <LinkIcon size={13} />
              <span>贴链接</span>
            </Button>
          </>
        ) : null}
        <span className="ml-auto flex">
          <Button size="icon-sm" variant="ghost" aria-label={`编辑${requestLabel(r)}`} title="编辑" onClick={() => setOpen({ kind: 'edit', request: r })}>
            <EditIcon size={14} />
          </Button>
          <Button size="icon-sm" variant="ghost" aria-label={`删除${requestLabel(r)}`} title="删除" onClick={() => setOpen({ kind: 'delete', request: r })}>
            <TrashIcon size={14} />
          </Button>
        </span>
      </>
    )
  }

  return (
    <AppShell
      user={user}
      title="求片管理"
      headerActions={
        <>
          <ResourceChannelsButton />
          <Button variant="primary" onClick={() => setOpen({ kind: 'new' })}>
            <PlusIcon size={14} />
            <span>新增求片</span>
          </Button>
        </>
      }
    >
      <div className="space-y-5">
        <Segmented
          tabs
          tone="plain"
          label="求片状态"
          value={filter}
          onChange={(next) => {
            setFilter(next)
            setPage(1)
          }}
          options={[
            { value: 'pending', label: '待处理', count: counts?.pending },
            { value: 'approved', label: '获取中', count: counts?.approved },
            { value: 'fulfilled', label: '已入库', count: counts?.fulfilled },
            { value: 'rejected', label: '已拒绝', count: counts?.rejected },
            { value: 'all', label: '全部', count: counts?.total },
          ]}
        />
        {query.isError ? (
          <p className="mrd-surface rounded-[24px] p-10 text-center text-xs" style={{ color: 'var(--mrd-danger)' }}>
            {errorText(query.error, '读取求片失败')}
          </p>
        ) : query.data && items.length === 0 ? (
          <p className="mrd-surface rounded-[24px] p-10 text-center text-xs" style={{ color: 'var(--mrd-text-secondary)' }}>
            {filter === 'pending' ? '没有待处理的求片' : '没有求片'}
          </p>
        ) : (
          <div className="grid gap-3 xl:grid-cols-2">
            {items.map((r) => (
              <RequestCard key={r.id} request={r} showRequester actions={actions(r)} />
            ))}
          </div>
        )}
        <Pager page={page} pageSize={PAGE_SIZE} total={total} onChange={setPage} />
      </div>

      <AnimatePresence>
        {open?.kind === 'new' ? <RequestDialog key="new" forOthers onClose={() => setOpen(null)} /> : null}
        {open?.kind === 'edit' ? <EditRequestDialog key="edit" admin request={open.request} onClose={() => setOpen(null)} /> : null}
        {open?.kind === 'link' ? <RequestLinkDialog key="link" request={open.request} onClose={() => setOpen(null)} /> : null}
        {open?.kind === 'search' ? (
          <ResourceSearchModal
            key="search"
            item={{ ...open.request, tmdb_id: Number(open.request.media_external_id) }}
            request={open.request}
            onClose={() => {
              setOpen(null)
              refresh()
            }}
          />
        ) : null}
        {open?.kind === 'reject' ? (
          <RejectDialog
            key="reject"
            request={open.request}
            pending={act.isPending}
            onClose={() => setOpen(null)}
            onReject={(reply) =>
              act.mutate({
                id: open.request.id,
                run: () => decideMediaRequest(open.request.id, 'rejected', reply),
                done: `已拒绝${requestLabel(open.request)}`,
              })
            }
          />
        ) : null}
        {open?.kind === 'delete' ? (
          <ConfirmDialog
            key="delete"
            danger
            title={`删除${requestLabel(open.request)}的求片？`}
            confirmLabel="删除"
            pending={act.isPending}
            onClose={() => setOpen(null)}
            onConfirm={() =>
              act.mutate({
                id: open.request.id,
                run: () => deleteMediaRequest(open.request.id),
                done: `已删除${requestLabel(open.request)}的求片`,
              })
            }
          >
            {open.request.subscription_id ? '对应的订阅会保留，继续找资源。' : '求片人那边也会一起消失。'}
          </ConfirmDialog>
        ) : null}
      </AnimatePresence>
    </AppShell>
  )
}

function RejectDialog({
  request,
  pending,
  onClose,
  onReject,
}: {
  request: MediaRequest
  pending: boolean
  onClose: () => void
  onReject: (reply: string | null) => void
}) {
  const [reply, setReply] = useState('')
  return (
    <Dialog
      onClose={onClose}
      width="sm"
      title={`拒绝${requestLabel(request)}`}
      footer={
        <>
          <Button onClick={onClose}>取消</Button>
          <Button variant="danger" disabled={pending} onClick={() => onReject(reply.trim() || null)}>
            拒绝
          </Button>
        </>
      }
    >
      <textarea
        autoFocus
        rows={3}
        maxLength={500}
        value={reply}
        onChange={(e) => setReply(e.target.value)}
        aria-label="回复"
        placeholder={`回复 ${request.requester_username}（可不填）`}
        className="mrd-input resize-none"
      />
    </Dialog>
  )
}
