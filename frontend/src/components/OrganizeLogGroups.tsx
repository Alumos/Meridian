import { useEffect, useRef, useState } from 'react'
import { useQuery } from '@tanstack/react-query'
import { AnimatePresence, motion } from 'motion/react'
import { CheckIcon } from './Icons'
import { OrganizeAuditTable, logToAuditRow, statusMeta, type OrganizeAuditRow } from './OrganizeAuditTable'
import { Segmented } from './Segmented'
import {
  fetchOrganizeGroupLogs,
  mediaImageUrl,
  type OrganizeLogGroup,
  type OrganizeLogRecord,
} from '../lib/api'

/** Rows rendered per step inside one table, so a season of hundreds of episodes stays light. */
const CHUNK = 50

/** Poster wall columns, shared with the loading placeholder. */
export const LOG_GRID =
  'mt-5 grid grid-cols-3 gap-x-3 sm:grid-cols-[repeat(auto-fill,minmax(128px,1fr))] sm:gap-x-4'

interface TableActions {
  onReidentify?: (log: OrganizeLogRecord) => void
  onRollback?: (logId: string) => void
  rollbackPending?: boolean
  selectedIds?: ReadonlySet<string>
  onToggleSelect?: (logId: string) => void
  onToggleAll?: (logIds: string[]) => void
}

/** Checkbox for a set of logs: checked when all are selected, mixed when only some are. */
function SelectionBox({
  ids,
  selectedIds,
  onToggle,
  label,
}: {
  ids: string[]
  selectedIds: ReadonlySet<string>
  onToggle: (ids: string[]) => void
  label: string
}) {
  const ref = useRef<HTMLInputElement>(null)
  const picked = ids.filter((id) => selectedIds.has(id)).length
  const all = ids.length > 0 && picked === ids.length
  useEffect(() => {
    if (ref.current) ref.current.indeterminate = picked > 0 && !all
  }, [picked, all])
  return (
    <label
      className={`absolute left-0 top-0 z-10 cursor-pointer p-2 transition-opacity focus-within:opacity-100 group-hover:opacity-100 pointer-coarse:opacity-100 ${
        selectedIds.size > 0 ? '' : 'opacity-0'
      }`}
    >
      <input
        ref={ref}
        type="checkbox"
        aria-label={label}
        checked={all}
        disabled={ids.length === 0}
        onChange={() => onToggle(ids)}
        className="peer sr-only"
      />
      <span
        className="flex h-5.5 w-5.5 items-center justify-center rounded-full border-[1.5px] border-white/90 text-white shadow-md transition-colors peer-focus-visible:ring-2 peer-focus-visible:ring-[var(--mrd-accent)]"
        style={{ backgroundColor: picked > 0 ? 'var(--mrd-accent)' : 'rgb(0 0 0 / 0.4)' }}
      >
        {all ? <CheckIcon size={12} /> : picked > 0 ? <span className="h-0.5 w-2 rounded-full bg-white" /> : null}
      </span>
    </label>
  )
}

/** Organize logs as a poster wall, one poster per work; an opened one unfolds under its row. */
export function OrganizeLogGroups({
  groups,
  status,
  q,
  emptyMessage,
  ...actions
}: {
  groups: OrganizeLogGroup[]
  status?: string
  q?: string
  emptyMessage: string
} & TableActions) {
  const [openKey, setOpenKey] = useState<string | null>(null)
  if (groups.length === 0) {
    return <OrganizeAuditTable rows={[]} emptyMessage={emptyMessage} />
  }
  return (
    // Dense flow lets later posters fill the row an unfolded panel would otherwise cut short.
    <div className={`${LOG_GRID} grid-flow-dense`}>
      {groups.map((g, i) => (
        <GroupTile
          key={g.key}
          index={i}
          group={g}
          open={g.key === openKey}
          dimmed={openKey !== null && g.key !== openKey && groups.some((o) => o.key === openKey)}
          onToggle={() => setOpenKey((k) => (k === g.key ? null : g.key))}
          status={status}
          q={q}
          actions={actions}
        />
      ))}
    </div>
  )
}

function seasonText(seasons: [number | null, number][] | null): string | null {
  const nums = (seasons ?? []).flatMap(([s]) => (s == null ? [] : [s])).sort((a, b) => a - b)
  if (nums.length === 0) return null
  const parts: string[] = []
  for (let i = 0; i < nums.length; ) {
    let j = i
    while (j + 1 < nums.length && nums[j + 1] === nums[j] + 1) j++
    const label = (n: number) => `S${String(n).padStart(2, '0')}`
    parts.push(j > i ? `${label(nums[i])}–${label(nums[j])}` : label(nums[i]))
    i = j + 1
  }
  return parts.join(', ')
}

function GroupTile({
  group,
  index,
  open,
  dimmed,
  onToggle,
  status,
  q,
  actions,
}: {
  group: OrganizeLogGroup
  index: number
  open: boolean
  dimmed: boolean
  onToggle: () => void
  status?: string
  q?: string
  actions: TableActions
}) {
  const poster = mediaImageUrl(group.poster_path, 360)
  const title = group.title ?? group.log?.source_path.split('/').pop() ?? '未识别文件'
  const meta = [
    group.release_year,
    group.media_kind === 'movie' ? null : seasonText(group.seasons),
    group.files > 1 ? `${group.files} 个文件` : null,
  ].filter(Boolean)
  // Indexed is the normal outcome, and a filtered wall shares one status: only mark the rest.
  const flagged = Object.entries(group.status_counts ?? {})
    .filter(([st]) => st !== 'indexed' && st !== status)
    .sort((a, b) => b[1] - a[1])
  const selected = group.log_ids.some((id) => actions.selectedIds?.has(id))

  return (
    <>
      <motion.div
        initial={{ opacity: 0, y: 14 }}
        animate={{ opacity: dimmed && !selected ? 0.45 : 1, y: 0 }}
        whileHover={{ opacity: 1 }}
        transition={{ type: 'spring', bounce: 0.18, duration: 0.5, delay: dimmed || open ? 0 : index * 0.012 }}
        className="group relative min-w-0 pb-5"
      >
        {actions.selectedIds && actions.onToggleAll ? (
          <SelectionBox
            ids={group.log_ids}
            selectedIds={actions.selectedIds}
            onToggle={actions.onToggleAll}
            label={`选择「${title}」的 ${group.files} 条记录`}
          />
        ) : null}
        <button
          type="button"
          onClick={onToggle}
          className="block w-full cursor-pointer text-left outline-none"
          aria-expanded={open}
          title={title}
        >
          <div
            className="relative flex aspect-[2/3] items-center justify-center overflow-hidden rounded-xl shadow-lg transition-shadow group-has-[button:focus-visible]:ring-2 group-has-[button:focus-visible]:ring-[var(--mrd-accent)]"
            style={{
              backgroundColor: 'var(--mrd-bg-subtle)',
              boxShadow: open || selected ? '0 0 0 2.5px var(--mrd-accent)' : undefined,
            }}
          >
            {poster ? (
              <img
                src={poster}
                alt=""
                loading="lazy"
                className="h-full w-full object-cover transition-transform duration-500 ease-[var(--mrd-ease-out)] motion-safe:group-hover:scale-105"
              />
            ) : (
              <span
                className="line-clamp-6 px-3 text-center text-[11px] leading-relaxed wrap-anywhere"
                style={{ color: 'var(--mrd-text-secondary)' }}
              >
                {title}
              </span>
            )}
            {flagged.length > 0 ? (
              <div className="absolute inset-x-1.5 bottom-1.5 flex flex-wrap gap-1">
                {flagged.map(([st, n]) => {
                  const badge = statusMeta(st)
                  return (
                    <span
                      key={st}
                      className="rounded-full px-2 py-0.5 text-[10px] font-medium"
                      style={{ backgroundColor: 'var(--mrd-bg-popover)', color: badge.color }}
                    >
                      {badge.label}
                      {group.files > 1 ? ` ${n}` : ''}
                    </span>
                  )
                })}
              </div>
            ) : null}
          </div>
          <p className="mt-2 truncate text-xs font-medium">{title}</p>
          <p className="truncate text-[11px]" style={{ color: 'var(--mrd-text-tertiary)' }}>
            {meta.join(' · ')}
          </p>
        </button>
      </motion.div>
      <AnimatePresence initial={false}>
        {open ? (
          <motion.div
            key="detail"
            // A fraction follows the content, so logs arriving mid-way do not make the panel jump.
            initial={{ gridTemplateRows: '0fr', opacity: 0 }}
            animate={{ gridTemplateRows: '1fr', opacity: 1 }}
            exit={{ gridTemplateRows: '0fr', opacity: 0 }}
            transition={{ type: 'spring', bounce: 0, duration: 0.42 }}
            className="col-span-full grid min-w-0"
          >
            <div className="min-h-0 min-w-0 overflow-hidden">
              {group.log ? (
                <OrganizeAuditTable rows={[logToAuditRow(group.log)]} {...actions} />
              ) : (
                <GroupLogs groupKey={group.key} status={status} q={q} actions={actions} />
              )}
              <div className="h-6" />
            </div>
          </motion.div>
        ) : null}
      </AnimatePresence>
    </>
  )
}

function GroupLogs({
  groupKey,
  status,
  q,
  actions,
}: {
  groupKey: string
  status?: string
  q?: string
  actions: TableActions
}) {
  const [season, setSeason] = useState<string | null>(null)
  const logsQuery = useQuery({
    queryKey: ['organize', 'logs', 'group', groupKey, status ?? '', q ?? ''],
    queryFn: () => fetchOrganizeGroupLogs(groupKey, { status, q }),
  })
  if (logsQuery.isLoading) {
    return (
      <div className="mt-4 h-40 animate-pulse rounded-2xl" style={{ backgroundColor: 'var(--mrd-bg-subtle)' }} />
    )
  }
  const seasons = new Map<string, OrganizeAuditRow[]>()
  for (const row of (logsQuery.data ?? []).map(logToAuditRow)) {
    const key = row.mediaKind === 'movie' || row.seasonNumber == null ? '' : String(row.seasonNumber)
    seasons.set(key, [...(seasons.get(key) ?? []), row])
  }
  const keys = [...seasons.keys()]
  const current = season !== null && seasons.has(season) ? season : (keys[0] ?? '')
  return (
    <>
      {keys.length > 1 ? (
        <Segmented
          tabs
          size="sm"
          label="选择季"
          className="mt-4"
          value={current}
          onChange={setSeason}
          options={keys.map((k) => ({
            value: k,
            label: k === '' ? '未分季' : `第 ${k} 季`,
            count: seasons.get(k)?.length,
          }))}
        />
      ) : null}
      <ChunkedTable key={current} rows={seasons.get(current) ?? []} actions={actions} />
    </>
  )
}

function ChunkedTable({ rows, actions }: { rows: OrganizeAuditRow[]; actions: TableActions }) {
  const [shown, setShown] = useState(CHUNK)
  const rest = rows.length - shown
  return (
    <>
      <OrganizeAuditTable rows={rows.slice(0, shown)} {...actions} />
      {rest > 0 ? (
        <button
          type="button"
          onClick={() => setShown((n) => n + CHUNK)}
          className="mt-2 w-full cursor-pointer rounded-xl py-2 text-xs font-medium hover:opacity-80"
          style={{ backgroundColor: 'var(--mrd-bg-subtle)', color: 'var(--mrd-text-secondary)' }}
        >
          显示更多（还有 {rest} 个）
        </button>
      ) : null}
    </>
  )
}
