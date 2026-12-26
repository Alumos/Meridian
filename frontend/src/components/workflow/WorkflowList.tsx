import { Fragment, useEffect, useState } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { useNavigate } from '@tanstack/react-router'
import { Button } from '../Button'
import { PlayIcon, PlusIcon } from '../Icons'
import { Switch } from '../Switch'
import {
  createWorkflow,
  fetchMediaProbeSettings,
  fetchWorkflows,
  probeAllMedia,
  runWorkflow,
  setWorkflowEnabled,
  subscribeServerEvents,
  updateMediaProbeSettings,
  type MediaProbeSettings,
  type MediaProbeSettingsResponse,
  type OutboxJobRecord,
  type WorkflowView,
} from '../../lib/api'
import { errorText, formatTime } from '../../lib/format'
import { useActiveTasks, useTaskEvents } from '../../lib/tasks'
import { RUN_STATUS_META } from './graph'
import { WorkflowProgress } from '../../pages/TasksPage'

export function WorkflowList() {
  const queryClient = useQueryClient()
  const navigate = useNavigate()
  const [creating, setCreating] = useState(false)
  const [newName, setNewName] = useState('')
  const [error, setError] = useState<string | null>(null)

  const listQuery = useQuery({ queryKey: ['workflows', 'list'], queryFn: fetchWorkflows })
  const mediaProbeQuery = useQuery({ queryKey: ['settings', 'media-probe'], queryFn: fetchMediaProbeSettings })

  useEffect(
    () =>
      subscribeServerEvents({
        onWorkflowRun: () => {
          void queryClient.invalidateQueries({ queryKey: ['workflows', 'list'] })
          void queryClient.invalidateQueries({ queryKey: ['settings', 'media-probe'] })
        },
        onWorkflowProgress: ({ run_id, progress }) =>
          queryClient.setQueryData<WorkflowView[]>(['workflows', 'list'], (prev) => prev?.map((wf) =>
            wf.last_run?.id === run_id ? { ...wf, last_run: { ...wf.last_run, progress } } : wf)),
        onResync: () => {
          void queryClient.invalidateQueries({ queryKey: ['workflows', 'list'] })
          void queryClient.invalidateQueries({ queryKey: ['settings', 'media-probe'] })
        },
      }),
    [queryClient],
  )

  const onError = (err: unknown) => setError(errorText(err, '操作失败'))
  const refresh = () => void queryClient.invalidateQueries({ queryKey: ['workflows', 'list'] })

  const probeMutation = useMutation({
    mutationFn: (payload: MediaProbeSettings) => updateMediaProbeSettings(payload),
    onSuccess: (res) => {
      queryClient.setQueryData(['settings', 'media-probe'], res)
      setError(null)
    },
    onError,
  })

  const createMutation = useMutation({
    mutationFn: () => createWorkflow(newName.trim()),
    onSuccess: (wf) => {
      refresh()
      void navigate({ to: '/automation/workflows/$id', params: { id: wf.id } })
    },
    onError,
  })
  const enabledMutation = useMutation({
    mutationFn: ({ id, enabled }: { id: string; enabled: boolean }) => setWorkflowEnabled(id, enabled),
    onSuccess: refresh,
    onError,
  })
  const runMutation = useMutation({ mutationFn: (id: string) => runWorkflow(id), onSuccess: refresh, onError })
  useTaskEvents()
  const probeAllJob = useActiveTasks().jobs.data?.jobs.find(
    (job) => job.topic === 'media.probe_batch' && job.payload?.all === true && !job.restart_hold,
  )
  const probeAllMutation = useMutation({
    mutationFn: probeAllMedia,
    onSuccess: () => {
      setError(null)
      void queryClient.invalidateQueries({ queryKey: ['tasks', 'active'] })
      void queryClient.invalidateQueries({ queryKey: ['settings', 'media-probe'] })
    },
    onError,
  })

  const workflows = listQuery.data ?? []
  const mediaInfoWf = workflows.find((wf) => wf.slug === 'system.media-info')

  return (
    <div className="space-y-4">
      <div className="flex flex-wrap items-center gap-2">
        {creating ? (
          <form
            className="flex items-center gap-2"
            onSubmit={(e) => {
              e.preventDefault()
              if (newName.trim()) createMutation.mutate()
            }}
          >
            <input
              autoFocus
              value={newName}
              maxLength={40}
              onChange={(e) => setNewName(e.target.value)}
              placeholder="工作流名称"
              className="mrd-input mrd-input-sm w-56"
            />
            <Button variant="primary" type="submit" disabled={!newName.trim() || createMutation.isPending}>
              创建
            </Button>
            <Button onClick={() => setCreating(false)}>
              取消
            </Button>
          </form>
        ) : (
          <Button variant="primary" onClick={() => setCreating(true)}>
            <PlusIcon size={13} />
            <span>新建工作流</span>
          </Button>
        )}
        {error && (
          <span className="text-xs" style={{ color: 'var(--mrd-danger)' }}>
            {error}
          </span>
        )}
      </div>

      {listQuery.isLoading ? (
        <p className="py-12 text-center text-xs" style={{ color: 'var(--mrd-text-secondary)' }}>
          正在读取工作流…
        </p>
      ) : (
        <div className="grid grid-cols-1 gap-3 md:grid-cols-2 2xl:grid-cols-3">
          {workflows.map((wf) => {
            const isMediaInfo = wf.slug === 'system.media-info'
            return (
              <Fragment key={wf.id}>
                <WorkflowCard
                  wf={wf}
                  probeData={isMediaInfo ? mediaProbeQuery.data : undefined}
                  onOpen={() => void navigate({ to: '/automation/workflows/$id', params: { id: wf.id } })}
                  onToggle={(enabled) => enabledMutation.mutate({ id: wf.id, enabled })}
                  onRun={() => runMutation.mutate(wf.id)}
                  probeAllJob={isMediaInfo ? probeAllJob : undefined}
                  probeAllBusy={probeAllMutation.isPending}
                  onProbeAll={isMediaInfo ? () => probeAllMutation.mutate() : undefined}
                />
                {isMediaInfo && (
                  <PostIngestProbeCard
                    data={mediaProbeQuery.data}
                    busy={probeMutation.isPending}
                    onUpdate={(next) => probeMutation.mutate(next)}
                    onOpenSettings={() =>
                      void navigate({ to: '/automation/workflows/$id', params: { id: wf.id } })
                    }
                  />
                )}
              </Fragment>
            )
          })}
          {!mediaInfoWf && (
            <PostIngestProbeCard
              data={mediaProbeQuery.data}
              busy={probeMutation.isPending}
              onUpdate={(next) => probeMutation.mutate(next)}
            />
          )}
        </div>
      )}
    </div>
  )
}

function WorkflowCard({
  wf,
  probeData,
  onOpen,
  onToggle,
  onRun,
  probeAllJob,
  probeAllBusy,
  onProbeAll,
}: {
  wf: WorkflowView
  probeData?: MediaProbeSettingsResponse
  onOpen: () => void
  onToggle: (enabled: boolean) => void
  onRun: () => void
  probeAllJob?: OutboxJobRecord
  probeAllBusy?: boolean
  onProbeAll?: () => void
}) {
  const run = wf.last_run
  const meta = run ? RUN_STATUS_META[run.status] : null
  const running = run?.status === 'pending' || run?.status === 'running'
  const missing = probeData ? probeData.stats.pending_total + probeData.stats.failed_total : 0
  return (
    <div
      role="link"
      tabIndex={0}
      onClick={onOpen}
      onKeyDown={(e) => e.key === 'Enter' && onOpen()}
      className="mrd-surface flex cursor-pointer flex-col gap-3 rounded-[22px] p-4 transition-shadow hover:shadow-lg"
      style={{ opacity: wf.enabled ? 1 : 0.72 }}
    >
      <div className="flex items-start gap-3">
        <div className="min-w-0 flex-1">
          <p className="truncate text-sm font-semibold">{wf.name}</p>
          {wf.description && (
            <p className="mt-0.5 line-clamp-2 text-xs leading-relaxed" style={{ color: 'var(--mrd-text-tertiary)' }}>
              {wf.description}
            </p>
          )}
        </div>
        <span onClick={(e) => e.stopPropagation()}>
          <Switch label="启用" checked={wf.enabled} onChange={onToggle} />
        </span>
      </div>

      {probeData && (
        <div className="space-y-0.5 text-[11px] leading-relaxed" style={{ color: 'var(--mrd-text-secondary)' }}>
          <p>
            每次最多 {probeData.settings.backfill_max_files} 个 · 间隔 {probeData.settings.interval_secs} 秒
          </p>
          <p style={{ color: 'var(--mrd-text-tertiary)' }}>
            已探测 {probeData.stats.probed_total.toLocaleString()} · 待探测{' '}
            {probeData.stats.pending_total.toLocaleString()}
            {probeData.stats.pending_shares > 0
              ? `（含分享 ${probeData.stats.pending_shares.toLocaleString()}）`
              : ''}
            {probeData.stats.failed_total > 0 && ` · 失败 ${probeData.stats.failed_total.toLocaleString()}`}
          </p>
          {probeAllJob?.progress?.current && (
            <p className="truncate" style={{ color: 'var(--mrd-text-tertiary)' }}>
              {probeAllJob.progress.current}
            </p>
          )}
        </div>
      )}

      <div className="flex items-center gap-2 text-xs" style={{ color: 'var(--mrd-text-secondary)' }}>
        <span>{wf.trigger_summary}</span>
        {wf.next_run_at && (
          <span style={{ color: 'var(--mrd-text-tertiary)' }}>· 下次 {formatTime(wf.next_run_at)}</span>
        )}
        <span className="ml-auto" />
        {onProbeAll && (probeAllJob || missing > 0) && (
          <Button
            variant="tonal"
            size="sm"
            disabled={probeAllBusy || Boolean(probeAllJob)}
            onClick={(e) => {
              e.stopPropagation()
              onProbeAll()
            }}
          >
            {probeAllJob
              ? `补齐中${probeAllJob.progress?.total ? ` ${probeAllJob.progress.done}/${probeAllJob.progress.total}` : ''}`
              : '全部补齐'}
          </Button>
        )}
        <Button
          variant="tonal"
          size="sm"
          disabled={running}
          onClick={(e) => {
            e.stopPropagation()
            onRun()
          }}
          aria-label="立即运行"
        >
          <PlayIcon size={11} />
          <span>{running ? '运行中' : '运行'}</span>
        </Button>
      </div>

      {run && meta && (
        <div className="border-t pt-2.5 text-xs" style={{ borderColor: 'var(--mrd-border-subtle)' }}>
          <div className="flex items-center gap-1.5">
            <span className="h-1.5 w-1.5 rounded-full" style={{ backgroundColor: meta.color }} />
            <span style={{ color: meta.color }}>{meta.label}</span>
            <span style={{ color: 'var(--mrd-text-tertiary)' }}>{formatTime(run.started_at)}</span>
          </div>
          {run.status === 'running' && <div className="mt-2"><WorkflowProgress progress={run.progress} /></div>}
          {run.summary && (
            <p className="mt-1 truncate" style={{ color: 'var(--mrd-text-secondary)' }} title={run.summary}>
              {run.summary}
            </p>
          )}
        </div>
      )}
    </div>
  )
}

function PostIngestProbeCard({
  data,
  busy,
  onUpdate,
  onOpenSettings,
}: {
  data?: MediaProbeSettingsResponse
  busy: boolean
  onUpdate: (next: MediaProbeSettings) => void
  onOpenSettings?: () => void
}) {
  const settings = data?.settings
  const enabled = Boolean(settings?.auto_probe_on_ingest)

  return (
    <div
      className="mrd-surface flex flex-col gap-3 rounded-[22px] p-4"
      style={{ opacity: enabled ? 1 : 0.72 }}
    >
      <div className="flex items-start gap-3">
        <div className="min-w-0 flex-1">
          <p className="truncate text-sm font-semibold">新入库后自动探测</p>
          <p className="mt-0.5 line-clamp-2 text-xs leading-relaxed" style={{ color: 'var(--mrd-text-tertiary)' }}>
            单次扫描、115 动态或分享整批入库全部完成时，仅将本批新入库文件统一排入后台探测队列，不触碰存量待探测剧集。
          </p>
        </div>
        <Switch
          label="启用"
          checked={enabled}
          disabled={busy || !settings}
          onChange={(v) => settings && onUpdate({ ...settings, auto_probe_on_ingest: v })}
        />
      </div>

      <div className="flex flex-wrap items-center gap-1.5 text-xs" style={{ color: 'var(--mrd-text-secondary)' }}>
        <span>事件触发 · 整批入库完成后</span>
        {settings && (
          <span style={{ color: 'var(--mrd-text-tertiary)' }}>
            · 间隔 {settings.interval_secs} 秒
          </span>
        )}
        {data && !data.ffprobe_available && (
          <span style={{ color: 'var(--mrd-danger)' }}>· 未检测到 ffprobe</span>
        )}
      </div>

      <div
        className="mt-auto flex items-center justify-between gap-2 border-t pt-2.5 text-xs"
        style={{ borderColor: 'var(--mrd-border-subtle)' }}
      >
        <label className="flex items-center gap-2" style={{ color: 'var(--mrd-text-secondary)' }}>
          <Switch
            label="包含分享入库文件"
            checked={Boolean(settings?.auto_probe_include_shares)}
            disabled={busy || !settings || !enabled}
            onChange={(v) => settings && onUpdate({ ...settings, auto_probe_include_shares: v })}
          />
          <span>包含分享入库文件</span>
        </label>
        {onOpenSettings && (
          <Button variant="tonal" size="sm" onClick={onOpenSettings}>
            调间隔
          </Button>
        )}
      </div>
    </div>
  )
}
