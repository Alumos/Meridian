import { useState } from 'react'
import { keepPreviousData, useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Button } from './Button'
import { ConfirmDialog, Dialog } from './Dialog'
import { FileIcon, FolderIcon } from './Icons'
import { Pager } from './Pager'
import { notify } from './Toaster'
import { errorText } from '../lib/format'
import {
  clearRecycleBin,
  deleteRecycled,
  fetchRecycleBin,
  formatBytes,
  restoreRecycled,
} from '../lib/api'

/** The 115 recycle bin of one account: restore, delete for good, or empty it. */
export function RecycleBinModal({
  accountId,
  onClose,
  onRestored,
}: {
  accountId: string
  onClose: () => void
  onRestored: () => void
}) {
  const queryClient = useQueryClient()
  const [page, setPage] = useState(1)
  const [selected, setSelected] = useState<Set<string>>(() => new Set())
  const [confirming, setConfirming] = useState<'selected' | 'all' | null>(null)
  const [password, setPassword] = useState('')

  const query = useQuery({
    queryKey: ['fs', 'recycle', accountId, page],
    queryFn: () => fetchRecycleBin(accountId, page),
    placeholderData: keepPreviousData,
  })
  const entries = query.data?.entries ?? []
  const total = query.data?.total ?? 0
  const allSelected = entries.length > 0 && entries.every((e) => selected.has(e.id))

  function reload() {
    setSelected(new Set())
    setConfirming(null)
    setPassword('')
    setPage(1)
    void queryClient.invalidateQueries({ queryKey: ['fs', 'recycle', accountId] })
  }

  const restore = useMutation({
    mutationFn: () => restoreRecycled({ account_id: accountId, ids: [...selected] }),
    onSuccess: ({ restored, failed }) => {
      if (restored) notify({ kind: 'ok', text: `已还原 ${restored} 项` })
      if (failed.length) notify({ kind: 'err', text: `${failed.length} 项未能还原：${failed[0]}` })
      reload()
      onRestored()
    },
    onError: (err) => notify({ kind: 'err', text: errorText(err, '还原失败') }),
  })
  const remove = useMutation({
    mutationFn: async () => {
      const key = password.trim() || undefined
      if (confirming === 'all') await clearRecycleBin({ account_id: accountId, password: key })
      else await deleteRecycled({ account_id: accountId, ids: [...selected], password: key })
    },
    onSuccess: () => {
      notify({ kind: 'ok', text: confirming === 'all' ? '回收站已清空' : `已彻底删除 ${selected.size} 项` })
      reload()
    },
    onError: (err) => notify({ kind: 'err', text: errorText(err, '删除失败') }),
  })

  function toggle(id: string) {
    setSelected((prev) => {
      const next = new Set(prev)
      if (!next.delete(id)) next.add(id)
      return next
    })
  }

  return (
    <Dialog
      title="115 回收站"
      width="lg"
      onClose={onClose}
      footer={
        <>
          <Button
            variant="ghost"
            className="mr-auto"
            style={{ color: 'var(--mrd-danger)' }}
            disabled={total === 0 || remove.isPending}
            onClick={() => setConfirming('all')}
          >
            清空
          </Button>
          <Button
            variant="danger-soft"
            disabled={selected.size === 0 || remove.isPending}
            onClick={() => setConfirming('selected')}
          >
            彻底删除
          </Button>
          <Button
            variant="primary"
            disabled={selected.size === 0 || restore.isPending}
            onClick={() => restore.mutate()}
          >
            {restore.isPending ? '还原中…' : selected.size ? `还原 ${selected.size} 项` : '还原'}
          </Button>
        </>
      }
    >
      {entries.length === 0 ? (
        <p className="py-12 text-center text-xs" style={{ color: 'var(--mrd-text-tertiary)' }}>
          {query.isError ? errorText(query.error, '无法读取回收站') : query.isLoading ? '正在读取…' : '回收站是空的'}
        </p>
      ) : (
        <>
          <label className="flex cursor-pointer items-center gap-3 px-2 py-2 text-xs" style={{ color: 'var(--mrd-text-secondary)' }}>
            <input
              type="checkbox"
              checked={allSelected}
              onChange={() => setSelected(allSelected ? new Set() : new Set(entries.map((e) => e.id)))}
            />
            <span>全选本页</span>
            <span className="ml-auto font-mono">{total}</span>
          </label>
          <ul>
            {entries.map((entry) => (
              <li key={entry.id}>
                <label className="flex cursor-pointer items-center gap-3 rounded-xl px-2 py-2 hover:bg-[var(--mrd-bg-subtle)]">
                  <input type="checkbox" checked={selected.has(entry.id)} onChange={() => toggle(entry.id)} />
                  <span className="shrink-0" style={{ color: 'var(--mrd-text-secondary)' }}>
                    {entry.is_dir ? <FolderIcon size={16} /> : <FileIcon size={16} />}
                  </span>
                  <span className="min-w-0 flex-1">
                    <span className="block truncate text-xs font-medium" title={entry.name}>
                      {entry.name}
                    </span>
                    <span className="block truncate text-[11px]" style={{ color: 'var(--mrd-text-tertiary)' }}>
                      {[
                        entry.parent_name,
                        entry.size_bytes ? formatBytes(entry.size_bytes) : null,
                        entry.deleted_at ? new Date(entry.deleted_at * 1000).toLocaleString() : null,
                      ]
                        .filter(Boolean)
                        .join(' · ')}
                    </span>
                  </span>
                </label>
              </li>
            ))}
          </ul>
          <Pager
            page={page}
            pageSize={query.data?.page_size ?? 50}
            total={total}
            onChange={(next) => {
              setSelected(new Set())
              setPage(next)
            }}
          />
        </>
      )}
      <ConfirmDialog
        open={confirming !== null}
        danger
        title={confirming === 'all' ? `清空回收站的 ${total} 项？` : `彻底删除 ${selected.size} 项？`}
        confirmLabel={remove.isPending ? '删除中…' : '彻底删除'}
        pending={remove.isPending || (query.data?.password_required === true && !password.trim())}
        onClose={() => setConfirming(null)}
        onConfirm={() => remove.mutate()}
      >
        <p>删除后无法找回。</p>
        {query.data?.password_required ? (
          <input
            type="password"
            inputMode="numeric"
            autoComplete="off"
            className="mrd-input mt-3 w-full"
            placeholder="115 安全密钥"
            aria-label="115 安全密钥"
            value={password}
            onChange={(e) => setPassword(e.target.value)}
          />
        ) : null}
      </ConfirmDialog>
    </Dialog>
  )
}
