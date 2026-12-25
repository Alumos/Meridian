import { useState } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Button } from './Button'
import { CopyIcon, RefreshIcon, ShieldCheckIcon } from './Icons'
import { Switch } from './Switch'
import { notify } from './Toaster'
import { anyErrorText as errorText } from '../lib/format'
import {
  executeDedup,
  fetchDedupPlan,
  fetchReplaceSettings,
  formatBytes,
  updateReplaceSettings,
  type DedupExecItem,
  type DedupGroup,
  type DedupOrigin,
} from '../lib/api'

/** Keys per cleanup request, so a large selection never outlives a gateway timeout. */
const DEDUP_KEYS_PER_REQUEST = 100

const ORIGIN_LABEL: Record<DedupOrigin, string> = {
  superseded: '已被洗版替换',
  parallel: '同位并存',
  skipped_source: '入库时跳过',
}

const STORAGE_LABEL: Record<string, string> = { p115: '115', local: '本地', share: '分享', none: '仅索引' }


function slotLabel(g: { season_number: number | null; episode_number: number | null }) {
  if (g.season_number == null || g.episode_number == null) return null
  return `S${String(g.season_number).padStart(2, '0')}E${String(g.episode_number).padStart(2, '0')}`
}

const chip = 'shrink-0 rounded-full px-2 py-0.5 text-[10px] font-medium'

export function VersionQualityTab() {
  const queryClient = useQueryClient()
  const [selected, setSelected] = useState<Set<string>>(() => new Set())
  const [confirming, setConfirming] = useState(false)
  const [progress, setProgress] = useState<{ done: number; total: number } | null>(null)
  const planQuery = useQuery({ queryKey: ['dedup', 'plan'], queryFn: fetchDedupPlan })
  const groups = planQuery.data?.groups ?? []
  const allKeys = groups.flatMap((g) => g.remove.map((e) => e.key))

  const execMutation = useMutation({
    mutationFn: async () => {
      const keys = [...selected]
      const items: DedupExecItem[] = []
      for (let i = 0; i < keys.length; i += DEDUP_KEYS_PER_REQUEST) {
        setProgress({ done: i, total: keys.length })
        try {
          items.push(...(await executeDedup(keys.slice(i, i + DEDUP_KEYS_PER_REQUEST))))
        } catch (err) {
          if (items.length === 0) throw err
          const text = errorText(err, '清理失败。')
          items.push(...keys.slice(i).map((key) => ({ key, ok: false, error: text })))
          break
        }
      }
      return items
    },
    onSettled: () => setProgress(null),
    onSuccess: (items) => {
      setConfirming(false)
      const failed = items.filter((i) => !i.ok)
      setSelected(new Set(failed.map((i) => i.key)))
      notify(
        failed.length === 0
          ? { kind: 'ok', text: `已清理 ${items.length} 个副本。` }
          : {
              kind: 'err',
              text: `清理成功 ${items.length - failed.length} 个，失败 ${failed.length} 个：${failed[0].error ?? '未知错误'}`,
            },
      )
      void queryClient.invalidateQueries({ queryKey: ['dedup', 'plan'] })
      void queryClient.invalidateQueries({ queryKey: ['organize', 'logs'] })
      void queryClient.invalidateQueries({ queryKey: ['media', 'search'] })
    },
    onError: (err) => {
      setConfirming(false)
      notify({ kind: 'err', text: errorText(err, '清理失败。') })
    },
  })

  const toggle = (key: string) =>
    setSelected((prev) => {
      const next = new Set(prev)
      if (next.has(key)) next.delete(key)
      else next.add(key)
      return next
    })
  const allSelected = allKeys.length > 0 && allKeys.every((k) => selected.has(k))

  return (
    <section className="mrd-surface rounded-2xl p-4 sm:p-5">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div className="flex items-center gap-2 text-sm font-semibold">
          <CopyIcon size={15} />
          <span>重复清理计划</span>
          {planQuery.data && (
            <span className="text-xs font-normal" style={{ color: 'var(--mrd-text-tertiary)' }}>
              {planQuery.data.total_remove} 个副本 · {formatBytes(planQuery.data.reclaim_bytes)}
            </span>
          )}
        </div>
        <div className="flex flex-wrap items-center gap-x-3 gap-y-2">
          {allKeys.length > 0 && (
            <label className="flex cursor-pointer items-center gap-1.5 text-xs">
              <input
                type="checkbox"
                checked={allSelected}
                onChange={() => setSelected(allSelected ? new Set() : new Set(allKeys))}
                className="h-4 w-4 cursor-pointer accent-[var(--mrd-accent)]"
              />
              <span>全选</span>
            </label>
          )}
          <ReplaceSwitch />
          <Button
            onClick={() => void planQuery.refetch()}
            disabled={planQuery.isFetching}
          >
            <RefreshIcon size={13} />
            <span>重新巡检</span>
          </Button>
        </div>
      </div>

      {selected.size > 0 && (
        <div
          className="mt-4 flex flex-wrap items-center gap-2 rounded-2xl border px-3.5 py-2 text-xs"
          style={{ borderColor: 'var(--mrd-danger)', backgroundColor: 'var(--mrd-danger-soft)' }}
        >
          <span className="mr-auto font-medium">已选 {selected.size} 个副本</span>
          {confirming ? (
            <>
              <span style={{ color: 'var(--mrd-danger)' }}>115 文件进回收站，本地文件移入 .meridian-recycle</span>
              <Button variant="danger" disabled={execMutation.isPending} onClick={() => execMutation.mutate()}>
                {execMutation.isPending
                  ? progress && progress.total > DEDUP_KEYS_PER_REQUEST
                    ? `清理中 ${progress.done}/${progress.total}`
                    : '清理中…'
                  : '确认清理'}
              </Button>
              <button
                type="button"
                onClick={() => setConfirming(false)}
                className="cursor-pointer rounded-xl px-3 py-1.5 font-medium"
              >
                取消
              </button>
            </>
          ) : (
            <>
              <Button variant="danger" onClick={() => setConfirming(true)}>
                清理所选
              </Button>
              <button
                type="button"
                onClick={() => setSelected(new Set())}
                className="cursor-pointer rounded-xl px-3 py-1.5 font-medium"
              >
                取消选择
              </button>
            </>
          )}
        </div>
      )}

      <div className="mt-4 space-y-2.5">
        {planQuery.isLoading && (
          <p className="py-6 text-center text-xs" style={{ color: 'var(--mrd-text-tertiary)' }}>
            巡检中…
          </p>
        )}
        {planQuery.isError && (
          <p className="py-6 text-center text-xs" style={{ color: 'var(--mrd-danger)' }}>
            {errorText(planQuery.error, '巡检失败。')}
          </p>
        )}
        {planQuery.data && groups.length === 0 && (
          <p className="py-6 text-center text-xs" style={{ color: 'var(--mrd-text-tertiary)' }}>
            没有重复副本
          </p>
        )}
        {groups.map((g) => (
          <DedupGroupCard
            key={`${g.keep.file_id}`}
            group={g}
            selected={selected}
            onToggle={toggle}
          />
        ))}
      </div>
    </section>
  )
}

function ReplaceSwitch() {
  const queryClient = useQueryClient()
  const queryKey = ['washing', 'replace']
  const { data } = useQuery({ queryKey, queryFn: fetchReplaceSettings })
  const save = useMutation({
    mutationFn: updateReplaceSettings,
    onSuccess: (next) => queryClient.setQueryData(queryKey, next),
    onError: (err) => notify({ kind: 'err', text: errorText(err, '保存失败。') }),
  })
  if (!data) return null
  return (
    <span className="flex items-center gap-2 text-xs" title="洗版后把被替换的旧版本移入回收站">
      洗版后自动清理
      <Switch
        checked={data.remove_old}
        disabled={save.isPending}
        onChange={(remove_old) => save.mutate({ remove_old })}
        label="洗版后自动清理旧版本"
      />
    </span>
  )
}

function DedupGroupCard({
  group,
  selected,
  onToggle,
}: {
  group: DedupGroup
  selected: Set<string>
  onToggle: (key: string) => void
}) {
  const slot = slotLabel(group)
  return (
    <div
      className="rounded-xl border p-3 text-xs"
      style={{ backgroundColor: 'var(--mrd-bg-subtle)', borderColor: 'var(--mrd-border-subtle)' }}
    >
      <div className="flex flex-wrap items-baseline gap-x-2">
        <span className="font-semibold">{group.title}</span>
        {group.release_year != null && (
          <span style={{ color: 'var(--mrd-text-tertiary)' }}>{group.release_year}</span>
        )}
        {slot && <span className="font-mono">{slot}</span>}
      </div>
      <div className="mt-2 flex items-center gap-2">
        <span className={chip} style={{ backgroundColor: 'var(--mrd-success-soft)', color: 'var(--mrd-success)' }}>
          保留
        </span>
        <span className="font-mono" style={{ color: 'var(--mrd-success)' }}>
          {group.keep.washing_score}
        </span>
        {group.keep.manual_locked && <ShieldCheckIcon size={12} />}
        <span className="min-w-0 truncate" title={group.keep.path}>
          {group.keep.path}
        </span>
      </div>
      {group.remove.map((e) => (
        <label key={e.key} className="mt-1.5 flex cursor-pointer items-center gap-2">
          <input
            type="checkbox"
            checked={selected.has(e.key)}
            onChange={() => onToggle(e.key)}
            className="h-4 w-4 shrink-0 cursor-pointer accent-[var(--mrd-accent)]"
          />
          <span className={chip} style={{ backgroundColor: 'var(--mrd-danger-soft)', color: 'var(--mrd-danger)' }}>
            {ORIGIN_LABEL[e.origin]}
          </span>
          <span className={chip} style={{ backgroundColor: 'var(--mrd-bg-surface)', color: 'var(--mrd-text-secondary)' }}>
            {STORAGE_LABEL[e.storage] ?? e.storage}
          </span>
          {e.washing_score != null && <span className="font-mono">{e.washing_score}</span>}
          <span className="min-w-0 flex-1 truncate" title={e.path} style={{ color: 'var(--mrd-text-secondary)' }}>
            {e.path}
          </span>
          {e.size_bytes != null && e.size_bytes > 0 && (
            <span className="shrink-0 font-mono" style={{ color: 'var(--mrd-text-tertiary)' }}>
              {formatBytes(e.size_bytes)}
            </span>
          )}
        </label>
      ))}
    </div>
  )
}
