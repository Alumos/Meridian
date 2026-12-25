import { useState } from 'react'
import { useMutation, useQuery } from '@tanstack/react-query'
import { GlassSelect } from './GlassSelect'
import { Button } from './Button'
import { Dialog } from './Dialog'
import type { CleanupRecordsRequest, CleanupRecordsResult } from '../lib/api'

const AGE_OPTIONS = [
  { value: '0', label: '全部时间' },
  { value: '7', label: '7 天前' },
  { value: '30', label: '30 天前' },
  { value: '90', label: '90 天前' },
]

/** Clears records by status and age; the button shows the dry-run count before deleting. */
export function RecordCleanupDialog({
  open,
  scope,
  statusOptions,
  defaultStatuses,
  note,
  cleanup,
  onClose,
  onDone,
}: {
  open: boolean
  scope: string
  statusOptions: { value: string; label: string }[]
  defaultStatuses: string[]
  note?: string
  cleanup: (body: CleanupRecordsRequest) => Promise<CleanupRecordsResult>
  onClose: () => void
  onDone: (deleted: number) => void
}) {
  const [statuses, setStatuses] = useState<string[]>(defaultStatuses)
  const [age, setAge] = useState('0')
  const olderThan = Number(age) || undefined

  const preview = useQuery({
    queryKey: ['record-cleanup', scope, statuses, age],
    queryFn: () => cleanup({ statuses, older_than_days: olderThan, dry_run: true }),
    enabled: open && statuses.length > 0,
    staleTime: 0,
    gcTime: 0,
  })
  const run = useMutation({
    mutationFn: () => cleanup({ statuses, older_than_days: olderThan, dry_run: false }),
    onSuccess: (res) => onDone(res.count),
  })

  const count = statuses.length === 0 ? 0 : (preview.data?.count ?? 0)
  const toggle = (value: string) =>
    setStatuses((prev) => (prev.includes(value) ? prev.filter((s) => s !== value) : [...prev, value]))

  return (
    <Dialog
      open={open}
      onClose={onClose}
      title="清理记录"
      footer={
        <>
          <Button onClick={onClose}>取消</Button>
          <Button variant="danger" disabled={count === 0 || preview.isFetching || run.isPending} onClick={() => run.mutate()}>
            {run.isPending ? '清理中…' : preview.isFetching ? '统计中…' : `清理 ${count} 条`}
          </Button>
        </>
      }
    >
      <div className="space-y-4">
        <div className="flex flex-wrap gap-1.5">
          {statusOptions.map((opt) => {
            const on = statuses.includes(opt.value)
            return (
              <button
                key={opt.value}
                type="button"
                aria-pressed={on}
                onClick={() => toggle(opt.value)}
                className="cursor-pointer rounded-full px-3 py-1 text-[11px] font-medium transition-colors"
                style={{
                  backgroundColor: on ? 'var(--mrd-accent)' : 'var(--mrd-bg-subtle)',
                  color: on ? '#fff' : 'var(--mrd-text-secondary)',
                }}
              >
                {opt.label}
              </button>
            )
          })}
        </div>
        <div className="w-36">
          <GlassSelect size="sm" ariaLabel="时间范围" value={age} onChange={setAge} options={AGE_OPTIONS} />
        </div>
        {note ? (
          <p className="text-[11px] leading-relaxed" style={{ color: 'var(--mrd-text-tertiary)' }}>
            {note}
          </p>
        ) : null}
        {run.isError ? (
          <p className="text-xs" style={{ color: 'var(--mrd-danger)' }}>
            {run.error instanceof Error ? run.error.message : '清理失败'}
          </p>
        ) : null}
      </div>
    </Dialog>
  )
}
