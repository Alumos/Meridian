import { useState } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Button } from './Button'
import { Dialog } from './Dialog'
import { ChevronDownIcon } from './Icons'
import { fetchDatabaseCleanup, startDatabaseCleanup, type CleanupCount, type CleanupKind } from '../lib/api'
import { errorText } from '../lib/format'
import { useActiveTasks, useTaskEvents } from '../lib/tasks'

const LABELS: Record<CleanupKind, string> = {
  duplicate_files: '重复的影片记录',
  unplayable_files: '网盘账号已移除的影片',
  empty_works: '没有片源的作品和剧集',
  duplicate_logs: '重复的整理记录',
  stale_logs: '影片已不在库里的整理记录',
  share_leftovers: '分享直连的残留',
  unused_nodes: '用不到的网盘文件缓存',
  subtitle_texts: '数据库里的字幕',
  unused_images: '用不到的图片',
  unused_probes: '用不到的媒体信息',
  expired_sessions: '过期的登录',
}

/** What is lost, for the kinds that are not selected on their own. */
const LOSSES: Partial<Record<CleanupKind, string>> = {
  unplayable_files: '播放进度和生成的 STRM 会一起删除，重新添加账号也不能恢复',
  empty_works: '重新入库时再刮削',
  stale_logs: '这些整理不能再撤销',
}

/** Duplicate and leftover rows of the database; nothing is shown while there are none. */
export function DatabaseCleanup() {
  const queryClient = useQueryClient()
  useTaskEvents()
  const { jobs } = useActiveTasks()
  const scan = useQuery({ queryKey: ['database-cleanup'], queryFn: fetchDatabaseCleanup, staleTime: 0 })
  // Only what was changed by hand; the rest follows `needs_review`.
  const [chosen, setChosen] = useState<Partial<Record<CleanupKind, boolean>>>({})
  const [confirming, setConfirming] = useState(false)

  const found = (scan.data ?? []).filter((c) => c.count > 0)
  const isOn = (c: CleanupCount) => chosen[c.kind] ?? !c.needs_review
  const selected = found.filter(isOn)
  const total = selected.reduce((sum, c) => sum + c.count, 0)

  const start = useMutation({
    mutationFn: () => startDatabaseCleanup(selected.map((c) => c.kind)),
    onSuccess: () => {
      setConfirming(false)
      setChosen({})
      void queryClient.invalidateQueries({ queryKey: ['tasks', 'active'] })
    },
  })
  const job = jobs.data?.jobs.find((j) => j.topic === 'system.database_cleanup')
  const busy = start.isPending || job !== undefined

  if (scan.isError) {
    return (
      <p className="px-5 text-xs" style={{ color: 'var(--mrd-danger)' }}>
        {errorText(scan.error, '数据检查没有完成')}
      </p>
    )
  }
  if (found.length === 0) return null

  return (
    <section className="mrd-surface rounded-[24px] p-5">
      <div className="flex min-h-9 items-center gap-3">
        <h2 className="text-sm font-semibold">数据清理</h2>
        <Button
          variant="primary"
          className="ml-auto"
          disabled={busy || total === 0 || scan.isFetching}
          onClick={() => setConfirming(true)}
        >
          {busy ? '清理中…' : `清理 ${total.toLocaleString()} 条`}
        </Button>
      </div>
      <ul className="mt-3 grid gap-x-8 lg:grid-cols-2">
        {found.map((c) => (
          <li key={c.kind} className="flex min-w-0 items-start gap-3 py-2.5">
            <input
              type="checkbox"
              aria-label={LABELS[c.kind]}
              checked={isOn(c)}
              disabled={busy}
              onChange={() => setChosen((prev) => ({ ...prev, [c.kind]: !isOn(c) }))}
              className="mt-0.5 h-4 w-4 shrink-0 cursor-pointer accent-[var(--mrd-accent)] disabled:cursor-default"
            />
            <details className="group min-w-0 flex-1 text-sm">
              <summary
                className={`flex list-none items-center gap-2 [&::-webkit-details-marker]:hidden ${
                  c.samples.length > 0 ? 'cursor-pointer' : 'pointer-events-none'
                }`}
              >
                <span className="min-w-0 truncate">{LABELS[c.kind]}</span>
                <span className="ml-auto shrink-0 tabular-nums" style={{ color: 'var(--mrd-text-secondary)' }}>
                  {c.count.toLocaleString()}
                </span>
                <ChevronDownIcon
                  size={14}
                  className={`shrink-0 opacity-60 transition-transform group-open:rotate-180 ${
                    c.samples.length > 0 ? '' : 'invisible'
                  }`}
                />
              </summary>
              {c.samples.length > 0 && (
                <ul
                  className="mt-2 max-h-48 space-y-1 overflow-y-auto text-xs wrap-anywhere"
                  style={{ color: 'var(--mrd-text-tertiary)' }}
                >
                  {c.samples.map((name, i) => (
                    <li key={i}>{name}</li>
                  ))}
                  {c.count > c.samples.length && <li>…</li>}
                </ul>
              )}
            </details>
          </li>
        ))}
      </ul>

      <Dialog
        open={confirming}
        onClose={() => setConfirming(false)}
        title={`清理 ${total.toLocaleString()} 条数据`}
        footer={
          <>
            <Button onClick={() => setConfirming(false)}>取消</Button>
            <Button variant="danger" disabled={busy || total === 0} onClick={() => start.mutate()}>
              清理
            </Button>
          </>
        }
      >
        <ul className="space-y-2.5 text-sm">
          {selected.map((c) => (
            <li key={c.kind}>
              <div className="flex justify-between gap-4">
                <span>{LABELS[c.kind]}</span>
                <span className="tabular-nums">{c.count.toLocaleString()}</span>
              </div>
              {LOSSES[c.kind] && (
                <p className="mt-0.5 text-xs" style={{ color: 'var(--mrd-warning)' }}>
                  {LOSSES[c.kind]}
                </p>
              )}
            </li>
          ))}
        </ul>
        {start.isError && (
          <p className="mt-3 text-xs" style={{ color: 'var(--mrd-danger)' }}>
            {errorText(start.error, '清理没有开始')}
          </p>
        )}
      </Dialog>
    </section>
  )
}
