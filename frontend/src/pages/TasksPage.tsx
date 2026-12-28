import { useEffect, useState } from 'react'
import { keepPreviousData, useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import { Button, LinkButton } from '../components/Button'
import { RUN_STATUS_META } from '../components/workflow/graph'
import { notify } from '../components/Toaster'
import { GlassSelect } from '../components/GlassSelect'
import { Segmented } from '../components/Segmented'
import { AppShell } from '../components/AppShell'
import { ChevronRightIcon, RotateCcwIcon, TrashIcon } from '../components/Icons'
import { OrganizeAuditTable, describeLogBatch, outcomeToAuditRow } from '../components/OrganizeAuditTable'
import { Pager } from '../components/Pager'
import { RecordCleanupDialog } from '../components/RecordCleanupDialog'
import { errorText } from '../lib/format'
import {
  LOG_BATCH_TOPICS,
  OUTBOX_DELETABLE_STATUSES,
  cleanupOutboxJobs,
  cleanupWorkflowRuns,
  cancelOutboxJob,
  cancelWorkflowRun,
  deleteOutboxJobs,
  deleteWorkflowRuns,
  formatBytes,
  fetchAllWorkflowRuns,
  fetchWorkflowRun,
  fetchOutboxJob,
  fetchOutboxJobs,
  resolveRestartHold,
  retryOutboxJob,
  runWorkflow,
  type AcquisitionRecord,
  type LogBatchReport,
  type OrganizeBatchReport,
  type OutboxJobRecord,
  type OutboxListResponse,
  type RestartHold,
  type CleanupRecordsRequest,
  type WorkflowRunWithWorkflow,
  type WorkflowRunProgress,
  type SessionUserInfo,
} from '../lib/api'
import { RECORD_ONLY_TOPICS, TOPIC_LABELS, activeRunsKey, jobTitle, useActiveTasks, useTaskEvents } from '../lib/tasks'

const PAGE_SIZE = 50

type Source = 'all' | 'workflow' | 'outbox'
const SOURCES = [ ['all', '全部'], ['workflow', '工作流'], ['outbox', '常规任务'] ] as const
const HISTORY_FILTERS = [ ['all', '全部状态'], ['succeeded', '已完成'], ['failed', '失败'], ['cancelled', '已取消'] ] as const
type Filter = (typeof HISTORY_FILTERS)[number][0]
const CLEANUP_STATUSES = [
  { value: 'succeeded', label: '已完成' },
  { value: 'failed', label: '失败或需处理' },
  { value: 'cancelled', label: '已取消' },
]
const OUTBOX_FAILURES = ['needs_manual_fix', 'dead_letter']
const STATUS_META: Record<OutboxJobRecord['status'], { label: string; color: string; bg: string }> = {
  pending: { label: '排队中', color: 'var(--mrd-text-secondary)', bg: 'var(--mrd-bg-subtle)' },
  running: { label: '执行中', color: 'var(--mrd-accent)', bg: 'var(--mrd-accent-soft)' },
  failed_retry: { label: '等待重试', color: 'var(--mrd-warning)', bg: 'var(--mrd-warning-soft)' },
  succeeded: { label: '已完成', color: 'var(--mrd-success)', bg: 'var(--mrd-success-soft)' },
  needs_manual_fix: { label: '需人工处理', color: 'var(--mrd-warning)', bg: 'var(--mrd-warning-soft)' },
  cancelled: { label: '已停止', color: 'var(--mrd-text-secondary)', bg: 'var(--mrd-bg-subtle)' },
  dead_letter: { label: '失败', color: 'var(--mrd-danger)', bg: 'var(--mrd-danger-soft)' },
}

type ScanSummary = Omit<OrganizeBatchReport, 'items'> & Partial<Pick<OrganizeBatchReport, 'items'>>

function scanReport(job: OutboxJobRecord): ScanSummary | null {
  return job.topic === 'media.scan' && job.result_summary
    ? (job.result_summary as unknown as ScanSummary)
    : null
}

/** One line on what a finished job did. */
function jobOutcome(job: OutboxJobRecord): string {
  if (job.last_error) return job.last_error
  const r = job.result_summary ?? {}
  const n = (k: string) => (typeof r[k] === 'number' ? (r[k] as number) : null)
  const report = scanReport(job)
  if (report) {
    return [
      `发现 ${report.discovered}`,
      `入库 ${report.indexed}`,
      report.needs_manual_fix ? `待纠偏 ${report.needs_manual_fix}` : null,
      report.duplicates + report.skipped ? `跳过 ${report.duplicates + report.skipped}` : null,
      report.failed ? `失败 ${report.failed}` : null,
    ]
      .filter(Boolean)
      .join(' · ')
  }
  if (LOG_BATCH_TOPICS.includes(job.topic)) return describeLogBatch(r as unknown as LogBatchReport)
  if ((job.topic === 'plugin.task' || job.topic === 'media.probe_batch') && typeof r.summary === 'string') return r.summary
  if (job.topic === 'p115.upload') {
    const failed = Array.isArray(r.failed) ? r.failed.length : 0
    const instant = n('instant_uploaded') ?? 0
    return `上传 ${n('uploaded') ?? 0} 个文件${instant ? `（秒传 ${instant}）` : ''}${failed ? ` · 失败 ${failed}` : ''}`
  }
  if (job.topic === 'p115.rapid') {
    const failed = Array.isArray(r.failed) ? r.failed.length : 0
    return `秒传 ${n('succeeded') ?? 0}/${n('total') ?? 0} 个文件${failed ? ` · 失败 ${failed}` : ''}`
  }
  if (job.topic === 'library.convert' || job.topic === 'share.convert') {
    const failed = Array.isArray(r.failed) ? r.failed.length : 0
    return `转存 ${n('converted') ?? 0} 个文件${failed ? ` · 失败 ${failed}` : ''}`
  }
  if (job.topic === 'share.patrol' || job.topic === 'share.purge') return describeShareJob(r)
  if (job.topic === 'media.delete') return describeMediaDelete(r)
  if (job.topic === 'library.delete') return describeLibraryDelete(r)
  if (job.topic === 'media.subtitle_fill') return describeSubtitleFill(r)
  if (job.topic === 'media.subtitle_download') {
    return [
      `下载 ${n('downloaded') ?? 0} 条`,
      n('moved') ? `从数据库移出 ${n('moved')} 条` : null,
      n('shares_skipped') ? `分享中 ${n('shares_skipped')} 条未下载` : null,
      n('failed_count') ? `失败 ${n('failed_count')}` : null,
      r.gave_up ? '连续失败，已提前结束' : null,
    ]
      .filter(Boolean)
      .join(' · ')
  }
  if (job.topic === 'system.database_cleanup') {
    const failed = n('failed_count')
    return `清理 ${n('removed') ?? 0} 条${failed ? ` · 失败 ${failed}` : ''}`
  }
  if (job.topic === 'account.relink') {
    const missing = n('missing')
    return `找回 ${n('relinked') ?? 0} 个文件${missing ? ` · 没找到 ${missing} 个` : ''}`
  }
  if (job.topic === 'media.refresh_metadata') {
    const missing = [r.has_poster ? null : '海报', r.has_backdrop ? null : '背景'].filter(Boolean)
    return `更新 ${n('episodes') ?? 0} 集${missing.length ? ` · 仍缺${missing.join('、')}` : ''}`
  }
  if (n('written_strm') !== null) return `写入 ${n('written_strm')} 份 STRM`
  return '—'
}

/** A finished job's failed items, one per line, or else its outcome. */
function jobDetails(job: OutboxJobRecord): string {
  const r = job.result_summary ?? {}
  if (job.topic === 'media.delete') {
    const via = [r.client, r.device].filter((v) => typeof v === 'string' && v).join(' · ')
    return [`${typeof r.user === 'string' ? r.user : '—'}${via ? `（${via}）` : ''}`, job.last_error].filter(Boolean).join('\n')
  }
  const skipped = job.topic === 'media.subtitle_fill' && Array.isArray(r.skipped) ? (r.skipped as string[]) : []
  const shareLines = [
    ...(Array.isArray(r.expired_shares) ? (r.expired_shares as string[]).map((s) => `失效：${s}`) : []),
    ...(Array.isArray(r.purged_works) ? (r.purged_works as string[]).map((w) => `已清理：${w}`) : []),
  ]
  const lines = Array.isArray(r.failed)
    ? [...shareLines, ...(r.failed as string[]), ...skipped]
    : Array.isArray(r.failures)
      ? (r.failures as (string | LogBatchReport['failures'][number])[]).map((f) =>
          typeof f === 'string' ? f : `${f.file_name}：${f.error}`,
        )
      : []
  return lines.length ? lines.join('\n') : jobOutcome(job)
}

/** `网盘文件 2 · 网盘目录 1 · 本地文件 6 · 图片 3` for a media entry deleted from a client. */
export function describeMediaDelete(r: Record<string, unknown>): string {
  const parts = [
    ['cloud_files', '网盘文件'],
    ['cloud_directories', '网盘目录'],
    ['local_files', '本地文件'],
    ['image_files', '图片'],
    ['organize_logs', '整理记录'],
  ]
    .map(([k, label]) => (typeof r[k] === 'number' && r[k] ? `${label} ${r[k]}` : null))
    .filter(Boolean)
  return parts.length ? parts.join(' · ') : '只移除了媒体库条目'
}

/** `删除 3/3 部 · 网盘文件 2 · 本地文件 6 · 失败 1` for a library preview delete job. */
export function describeLibraryDelete(r: Record<string, unknown>): string {
  const deleted = typeof r.deleted_items === 'number' ? r.deleted_items : 0
  const total = typeof r.total === 'number' ? r.total : deleted
  const failed = Array.isArray(r.failed) ? r.failed.length : 0
  const detail = describeMediaDelete(r)
  return [
    `删除 ${deleted}/${total} ${r.episodes ? '集' : '部'}`,
    detail !== '只移除了媒体库条目' ? detail : null,
    failed ? `失败 ${failed}` : null,
  ]
    .filter(Boolean)
    .join(' · ')
}

/** `检查 12 · 失效 2 · 清理 1 个分享（3 个文件）` for a share patrol or cleanup. */
function describeShareJob(r: Record<string, unknown>): string {
  const count = (k: string) => (typeof r[k] === 'number' ? (r[k] as number) : 0)
  const failed = Array.isArray(r.failed) ? r.failed.length : 0
  const parts = [
    'checked' in r ? `检查 ${count('checked')}` : null,
    'checked' in r ? `有效 ${count('valid')}` : null,
    count('expired') ? `失效 ${count('expired')}` : null,
    count('skipped') ? `暂时无法检查 ${count('skipped')}` : null,
    count('purged_shares') || !('checked' in r)
      ? `清理 ${count('purged_shares')} 个分享（${count('purged_files')} 个文件）`
      : null,
    count('queued_converts') ? `转存非长期分享 ${count('queued_converts')}` : null,
    failed ? `失败 ${failed}` : null,
  ].filter(Boolean)
  return parts.join(' · ')
}

/** `繁转简 2 · AI 翻译 10 · 跳过 1 · 失败 1` for a subtitle fill job. */
export function describeSubtitleFill(r: Record<string, unknown>): string {
  const count = (k: string) => (typeof r[k] === 'number' ? (r[k] as number) : 0)
  const len = (k: string) => (Array.isArray(r[k]) ? (r[k] as unknown[]).length : 0)
  const parts = [
    count('converted') ? `繁转简 ${count('converted')}` : null,
    count('translated') ? `AI 翻译 ${count('translated')}` : null,
    len('skipped') ? `跳过 ${len('skipped')}` : null,
    len('failed') ? `失败 ${len('failed')}` : null,
  ].filter(Boolean)
  return parts.length ? parts.join(' · ') : '没有需要补齐的字幕'
}

function duration(ms: number): string {
  const secs = Math.max(0, Math.round(ms / 1000))
  if (secs < 60) return `${secs} 秒`
  if (secs < 3600) return `${Math.floor(secs / 60)} 分 ${secs % 60} 秒`
  return `${Math.floor(secs / 3600)} 小时 ${Math.floor((secs % 3600) / 60)} 分`
}

export function TasksPage({ user, failedOnly = false }: { user: SessionUserInfo; failedOnly?: boolean }) {
  const queryClient = useQueryClient()
  useTaskEvents()

  const retryMutation = useMutation({
    mutationFn: retryOutboxJob,
    onSuccess: () => void queryClient.invalidateQueries({ queryKey: ['tasks'] }),
    onError: (err) =>
      notify({ kind: 'err', text: errorText(err, '重试失败，请稍后再试。') }),
  })

  return (
    <AppShell user={user} title="任务记录">
      <div className="space-y-5">
        <RestartHolds />
        <ActiveTasks onRetry={(id) => retryMutation.mutate(id)} retrying={retryMutation.isPending} />
        <TaskHistory
          key={String(failedOnly)}
          failedOnly={failedOnly}
          onRetry={(id) => retryMutation.mutate(id)}
          retrying={retryMutation.isPending}
        />
      </div>
    </AppShell>
  )
}

/** What a restart from the settings page left to decide: continue or cancel. */
function RestartHolds() {
  const queryClient = useQueryClient()
  const held = useActiveTasks().jobs.data?.restart_hold
  const resolve = useMutation({
    mutationFn: ({ jobs, resume }: { jobs: RestartHold; resume: boolean }) => resolveRestartHold(jobs, resume),
    onSettled: () => void queryClient.invalidateQueries({ queryKey: ['tasks'] }),
    onError: (error) => notify({ kind: 'err', text: error.message }),
  })
  if (!held || (held.current.length === 0 && held.queued === 0)) return null

  const row = (jobs: RestartHold, title: string, detail: string, cancelLabel: string) => (
    <div className="flex flex-wrap items-center justify-between gap-3">
      <div className="min-w-0 flex-1">
        <p className="truncate text-sm font-semibold">{title}</p>
        <p className="text-[11px]" style={{ color: 'var(--mrd-text-tertiary)' }}>{detail}</p>
      </div>
      <div className="flex gap-2">
        <Button variant="danger-soft" size="sm" disabled={resolve.isPending} onClick={() => resolve.mutate({ jobs, resume: false })}>{cancelLabel}</Button>
        <Button variant="primary" size="sm" disabled={resolve.isPending} onClick={() => resolve.mutate({ jobs, resume: true })}>继续</Button>
      </div>
    </div>
  )
  return (
    <section className="space-y-2">
      <h2 className="text-sm font-semibold">重启前的任务</h2>
      <div className="mrd-surface space-y-4 rounded-[20px] p-4">
        {held.current.length > 0 && row('current', held.current.map(jobTitle).join('、'), '重启时正在执行', '取消')}
        {held.queued > 0 && row('queued', `${held.queued} 个排队任务`, '重启时等待执行', '全部取消')}
      </div>
    </section>
  )
}

function ActiveTasks({ onRetry, retrying }: { onRetry: (id: string) => void; retrying: boolean }) {
  const { jobs: activeQuery, runs: activeRuns, downloads: downloadsQuery } = useActiveTasks()
  const queryClient = useQueryClient()
  const cancel = useMutation({
    mutationFn: cancelWorkflowRun,
    onSuccess: () => { void queryClient.invalidateQueries({ queryKey: activeRunsKey }) },
    onError: (error) => notify({ kind: 'err', text: error.message }),
  })
  const cancelJob = useMutation({
    mutationFn: cancelOutboxJob,
    onSuccess: (job) => {
      queryClient.setQueryData<OutboxListResponse>(['tasks', 'active'], (prev) => prev && ({
        ...prev,
        jobs: prev.jobs.flatMap((current) => current.id !== job.id ? [current] : job.status === 'cancelled' ? [] : [{ ...current, cancel_requested: true }]),
      }))
      void queryClient.invalidateQueries({ queryKey: ['tasks'] })
    },
    onError: (error) => notify({ kind: 'err', text: error.message }),
  })
  const [now, setNow] = useState(() => Date.now())
  const held = activeQuery.data?.restart_hold
  const jobs = (activeQuery.data?.jobs ?? []).filter((job) => !job.restart_hold)
  const runs = activeRuns.data?.items ?? []
  const downloads = downloadsQuery.data ?? []
  const running = runs.length + jobs.length + downloads.length > 0
  useEffect(() => {
    if (!running) return
    const timer = window.setInterval(() => setNow(Date.now()), 1000)
    return () => window.clearInterval(timer)
  }, [running])
  return (
    <section className="space-y-2">
      <h2 className="text-sm font-semibold">进行中 {running && `· ${(activeRuns.data?.total ?? 0) + (activeQuery.data?.total ?? 0) - (held ? held.current.length + held.queued : 0) + downloads.length}`}</h2>
      {activeQuery.isError || activeRuns.isError ? <p className="text-xs">部分任务暂时无法读取。</p> : !running && <p className="text-xs" style={{ color: 'var(--mrd-text-tertiary)' }}>{activeQuery.isLoading || activeRuns.isLoading ? '正在读取任务…' : '没有进行中的任务'}</p>}
      <div className="grid grid-cols-1 gap-3 md:grid-cols-2">
      {downloads.map((a) => <DownloadCard key={a.id} a={a} />)}
      {runs.map((run) => (
        <article key={run.id} className="mrd-surface min-w-0 space-y-3 rounded-[20px] p-4">
          <div className="flex items-start justify-between gap-3">
            <div className="min-w-0">
              <p className="truncate text-sm font-semibold">{run.workflow_name}</p>
              <p className="text-[11px]" style={{ color: 'var(--mrd-text-tertiary)' }}>
                {workflowSource(run)} · {run.trigger_kind === 'schedule' ? '定时' : '手动'} · {run.status === 'running' ? `已运行 ${duration(now - Date.parse(run.started_at))}` : '等待执行'}
              </p>
            </div>
            <span className="shrink-0 text-xs" style={{ color: RUN_STATUS_META[run.status].color }}>{run.cancel_requested ? '正在停止' : RUN_STATUS_META[run.status].label}</span>
          </div>
          {run.status === 'running' && <WorkflowProgress progress={run.progress} />}
          <div className="flex items-center justify-end gap-3 text-xs">
            <LinkButton variant="ghost" size="sm" to="/automation/workflows/$id" params={{ id: run.workflow_id }}>查看画布</LinkButton>
            <Button variant="danger-soft" size="sm" disabled={run.cancel_requested || cancel.isPending} onClick={() => cancel.mutate(run.id)}>停止</Button>
          </div>
        </article>
      ))}
      {jobs.map((job) => {
        const meta = STATUS_META[job.status]
        const p = job.progress
        const ratio = p && p.total > 0 ? p.done / p.total : null
        return (
          <article key={job.id} className="mrd-surface min-w-0 space-y-3 rounded-[20px] p-4">
            <div className="flex items-start justify-between gap-3">
              <div className="min-w-0">
                <p className="truncate text-sm font-semibold">{jobTitle(job)}</p>
                <p className="text-[11px]" style={{ color: 'var(--mrd-text-tertiary)' }}>
                  {TOPIC_LABELS[job.topic] ?? job.topic} · {new Date(job.created_at).toLocaleTimeString()}
                </p>
              </div>
              <span
                className="shrink-0 rounded-full px-2 py-0.5 text-[10px] font-medium"
                style={{ backgroundColor: meta.bg, color: meta.color }}
              >
                {job.cancel_requested ? '正在停止' : meta.label}
              </span>
            </div>

            {job.status === 'failed_retry' ? (
              <div className="flex items-center justify-between gap-3 text-xs">
                <p className="line-clamp-2 min-w-0 wrap-anywhere" style={{ color: 'var(--mrd-warning)' }}>
                  {job.last_error}
                </p>
                <Button variant="tonal" size="sm" disabled={retrying} onClick={() => onRetry(job.id)}>
                  立即重试
                </Button>
              </div>
            ) : (
              <div className="space-y-1.5">
                <div className="h-1.5 overflow-hidden rounded-full" style={{ backgroundColor: 'var(--mrd-bg-subtle)' }}>
                  <div
                    className={`h-full rounded-full transition-[width] duration-500 ${ratio === null ? 'mrd-idle-bar w-full' : ''}`}
                    style={{
                      backgroundColor: 'var(--mrd-accent)',
                      width: ratio === null ? undefined : `${Math.max(ratio * 100, 2)}%`,
                    }}
                  />
                </div>
                <div
                  className="flex items-center justify-between gap-3 text-[11px]"
                  style={{ color: 'var(--mrd-text-tertiary)' }}
                >
                  <span className="min-w-0 truncate">{p?.current ??
                      (job.status === 'pending' ? '等待执行' : p && p.total > 0 ? '收尾中' : '准备中')}</span>
                  {p && p.total > 0 ? (
                    <span className="shrink-0 font-mono">
                      {p.done} / {p.total} · {Math.min(100, Math.round((p.done * 100) / p.total))}%
                    </span>
                  ) : null}
                </div>
              </div>
            )}
            <div className="flex flex-wrap items-center justify-end gap-2 text-xs">
              {job.cancel_requested && <span className="text-[11px]" style={{ color: 'var(--mrd-text-tertiary)' }}>当前操作结束后停止</span>}
              <Button variant="danger-soft" size="sm" disabled={job.cancel_requested || cancelJob.isPending || (job.status === 'failed_retry' && retrying)} onClick={() => cancelJob.mutate(job.id)}>停止</Button>
            </div>
          </article>
        )
      })}
      </div>
    </section>
  )
}

const DOWNLOADER_LABELS: Record<string, string> = { 'org.meridian.offline115': '115 离线下载' }

function DownloadCard({ a }: { a: AcquisitionRecord }) {
  const pct = Math.min(100, Math.max(0, a.progress))
  const episode = a.season == null ? null : a.episodes.length ? `第 ${a.season} 季 第 ${a.episodes.join('、')} 集` : `第 ${a.season} 季`
  return (
    <article className="mrd-surface min-w-0 space-y-3 rounded-[20px] p-4">
      <div className="min-w-0">
        <p className="truncate text-sm font-semibold" title={a.release_name}>{a.subscription_title ?? a.release_name}</p>
        <p className="truncate text-[11px]" style={{ color: 'var(--mrd-text-tertiary)' }}>
          {[DOWNLOADER_LABELS[a.downloader_plugin_id] ?? '下载', episode, new Date(a.created_at).toLocaleTimeString()].filter(Boolean).join(' · ')}
        </p>
      </div>
      <div className="space-y-1.5">
        <div className="h-1.5 overflow-hidden rounded-full" style={{ backgroundColor: 'var(--mrd-bg-subtle)' }}>
          <div
            className={`h-full rounded-full transition-[width] duration-500 ${pct === 0 ? 'mrd-idle-bar w-full' : ''}`}
            style={{ backgroundColor: 'var(--mrd-accent)', width: pct === 0 ? undefined : `${Math.max(pct, 2)}%` }}
          />
        </div>
        <div className="flex items-center justify-between gap-3 text-[11px]" style={{ color: 'var(--mrd-text-tertiary)' }}>
          <span className="min-w-0 truncate">{[a.subscription_title ? a.release_name : null, a.size_bytes ? formatBytes(a.size_bytes) : null].filter(Boolean).join(' · ')}</span>
          <span className="shrink-0 font-mono">{pct.toFixed(pct < 10 ? 1 : 0)}%</span>
        </div>
      </div>
    </article>
  )
}

function workflowSource(run: WorkflowRunWithWorkflow) {
  return run.is_system_template ? '系统工作流' : '工作流'
}

export function WorkflowProgress({ progress }: { progress?: WorkflowRunProgress | null }) {
  const percent = progress && progress.total > 0 ? Math.min(100, Math.round(progress.done * 100 / progress.total)) : null
  return (
    <div className="space-y-1.5 text-[11px]" style={{ color: 'var(--mrd-text-secondary)' }}>
      {progress && <p className="truncate font-medium" title={progress.node_label}>步骤 {progress.step_index}/{progress.step_total} · {progress.node_label}</p>}
      <div className="h-1.5 overflow-hidden rounded-full" style={{ backgroundColor: 'var(--mrd-bg-subtle)' }}>
        <div className={`h-full rounded-full transition-[width] ${percent === null ? 'mrd-idle-bar w-full' : ''}`} style={{ width: percent === null ? undefined : `${percent}%`, backgroundColor: 'var(--mrd-accent)' }} />
      </div>
      <div className="flex justify-between gap-2">
        <span className="truncate" title={progress?.current ?? undefined}>{progress?.current ?? '正在准备…'}</span>
        {percent !== null && progress && <span className="shrink-0 font-mono">{progress.done} / {progress.total} · {percent}%</span>}
      </div>
      {progress?.succeeded != null && <p>成功 {progress.succeeded} · 未成功 {progress.failed ?? 0}</p>}
    </div>
  )
}

type HistoryItem = { kind: 'outbox'; job: OutboxJobRecord } | { kind: 'workflow'; run: WorkflowRunWithWorkflow }
const rowId = (row: HistoryItem) => row.kind === 'workflow' ? row.run.id : row.job.id
const rowStart = (row: HistoryItem) => row.kind === 'workflow' ? row.run.started_at : row.job.created_at
const rowEnd = (row: HistoryItem) => row.kind === 'workflow' ? (row.run.finished_at ?? row.run.started_at) : row.job.updated_at
const rowTitle = (row: HistoryItem) => row.kind === 'workflow' ? row.run.workflow_name : jobTitle(row.job)
const rowOutcome = (row: HistoryItem) => row.kind === 'workflow' ? (row.run.summary ?? '—') : jobOutcome(row.job)
const rowFailed = (row: HistoryItem) => row.kind === 'workflow' ? row.run.status === 'failed' : OUTBOX_FAILURES.includes(row.job.status)
const clock = (iso: string) => new Date(iso).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' })

/** Counts that come with every routine run and say nothing happened by themselves. */
const ROUTINE_COUNTS = /(发现|检查|有效|跳过|正常|重复)\s*\d+|\d+ 天前/g

/** A finished run that changed nothing. Wording it does not recognise counts as a result, so nothing gets hidden. */
export function isQuietOutcome(outcome: string): boolean {
  if (outcome === '—') return true
  const rest = outcome.replace(ROUTINE_COUNTS, '')
  if (/[1-9]|仍缺/.test(rest)) return false
  return /\d/.test(outcome) || /没有|无需|暂无/.test(outcome)
}

const isQuiet = (row: HistoryItem) =>
  (row.kind === 'workflow' ? row.run.status : row.job.status) === 'succeeded' && isQuietOutcome(rowOutcome(row))

function dayLabel(iso: string): string {
  const date = new Date(iso)
  const days = Math.round((new Date().setHours(0, 0, 0, 0) - new Date(iso).setHours(0, 0, 0, 0)) / 86_400_000)
  return days === 0 ? '今天' : days === 1 ? '昨天' : date.toLocaleDateString('zh-CN', { month: 'long', day: 'numeric', weekday: 'short' })
}

/** Splits the page by day and folds each day's runs without changes into one entry. */
function groupRows(rows: HistoryItem[]): { day: string; entries: HistoryItem[][] }[] {
  const days: { day: string; entries: HistoryItem[][] }[] = []
  let quiet: HistoryItem[] | null = null
  for (const row of rows) {
    const day = dayLabel(rowStart(row))
    if (days.at(-1)?.day !== day) {
      days.push({ day, entries: [] })
      quiet = null
    }
    if (quiet && isQuiet(row)) {
      quiet.push(row)
      continue
    }
    const entry = [row]
    days[days.length - 1].entries.push(entry)
    if (isQuiet(row)) quiet = entry
  }
  return days
}

async function loadPrefix<T>(count: number, load: (page: number, size: number) => Promise<{ items: T[]; total: number }>) {
  const size = Math.min(count, 100)
  const first = await load(1, size)
  const rest = Math.ceil(Math.min(first.total, count) / size) - 1
  const items = [...first.items]
  for (let page = 2; page <= rest + 1; page++) items.push(...(await load(page, size)).items)
  return { items: items.slice(0, count), total: first.total }
}

async function fetchHistory(source: Source, filter: Filter, page: number) {
  const jobs = filter === 'all' ? OUTBOX_DELETABLE_STATUSES.join(',') : filter === 'failed' ? OUTBOX_FAILURES.join(',') : filter
  const runs = filter === 'all' ? 'succeeded,failed,cancelled' : filter
  const loadJobs = async (p: number, size: number) => {
    const result = await fetchOutboxJobs({ status: jobs, page: p, pageSize: size })
    return { items: result.jobs.map((job): HistoryItem => ({ kind: 'outbox', job })), total: result.total }
  }
  const loadRuns = async (p: number, size: number) => {
    const result = await fetchAllWorkflowRuns({ status: runs, page: p, pageSize: size })
    return { items: result.items.map((run): HistoryItem => ({ kind: 'workflow', run })), total: result.total }
  }
  if (source === 'workflow') return loadRuns(page, PAGE_SIZE)
  if (source === 'outbox') return loadJobs(page, PAGE_SIZE)
  // In the combined view, the first N entries of each source contain the global first N.
  const [a, b] = await Promise.all([
    loadPrefix(page * PAGE_SIZE, loadJobs),
    loadPrefix(page * PAGE_SIZE, loadRuns),
  ])
  const items = [...a.items, ...b.items].sort((x, y) => Date.parse(rowStart(y)) - Date.parse(rowStart(x)) || rowId(y).localeCompare(rowId(x)))
  return { items: items.slice((page - 1) * PAGE_SIZE, page * PAGE_SIZE), total: a.total + b.total }
}

async function cleanupHistory(source: Source, body: CleanupRecordsRequest) {
  const statuses = body.statuses ?? []
  const jobStatuses = statuses.flatMap((status) => status === 'failed' ? OUTBOX_FAILURES : [status])
  const results = await Promise.all([
    source !== 'workflow' && jobStatuses.length ? cleanupOutboxJobs({ ...body, statuses: jobStatuses }) : null,
    source !== 'outbox' && statuses.length ? cleanupWorkflowRuns(body) : null,
  ])
  return { count: results.reduce((sum, result) => sum + (result?.count ?? 0), 0), dry_run: body.dry_run ?? false }
}

function TaskHistory({ failedOnly, onRetry, retrying }: { failedOnly: boolean; onRetry: (id: string) => void; retrying: boolean }) {
  const queryClient = useQueryClient()
  const [source, setSource] = useState<Source>('all')
  const [filter, setFilter] = useState<Filter>(failedOnly ? 'failed' : 'all')
  const [page, setPage] = useState(1)
  const [selected, setSelected] = useState<Set<string>>(new Set())
  const [expanded, setExpanded] = useState<string | null>(null)
  const [openQuiet, setOpenQuiet] = useState<Set<string>>(new Set())
  const [confirm, setConfirm] = useState(false)
  const [cleanupOpen, setCleanupOpen] = useState(false)
  const query = useQuery({ queryKey: ['tasks', 'history', source, filter, page], queryFn: () => fetchHistory(source, filter, page), placeholderData: keepPreviousData })
  const rows = query.data?.items ?? []
  const ready = !query.isPlaceholderData
  const clear = () => { setSelected(new Set()); setExpanded(null); setConfirm(false) }
  const refresh = () => void queryClient.invalidateQueries({ queryKey: ['tasks'] })
  const emptyPage = page > 1 && ready && query.data !== undefined && rows.length === 0
  useEffect(() => { if (emptyPage) setPage((p) => p - 1) }, [emptyPage])
  const remove = useMutation({
    mutationFn: async () => {
      const runs = rows.filter((r) => r.kind === 'workflow' && selected.has(rowId(r))).map(rowId)
      const jobs = rows.filter((r) => r.kind === 'outbox' && selected.has(rowId(r))).map(rowId)
      const results = await Promise.all([runs.length ? deleteWorkflowRuns(runs) : null, jobs.length ? deleteOutboxJobs(jobs) : null])
      return results.reduce((sum, result) => sum + (result?.deleted ?? 0), 0)
    },
    onSuccess: (count) => { clear(); refresh(); notify({ kind: 'ok', text: `已删除 ${count} 条任务记录。` }) },
    onError: (error) => { refresh(); setConfirm(false); notify({ kind: 'err', text: error.message }) },
  })
  const rerun = useMutation({
    mutationFn: runWorkflow,
    onSuccess: () => { refresh(); notify({ kind: 'ok', text: '工作流已加入执行队列。' }) },
    onError: (error) => notify({ kind: 'err', text: error.message }),
  })
  const toggle = (id: string) => {
    setConfirm(false)
    setSelected((prev) => { const next = new Set(prev); if (next.has(id)) next.delete(id); else next.add(id); return next })
  }
  const historyRow = (row: HistoryItem) => {
    const id = rowId(row)
    const wf = row.kind === 'workflow' ? row.run : null
    const job = row.kind === 'outbox' ? row.job : null
    const title = rowTitle(row)
    const meta = wf ? RUN_STATUS_META[wf.status] : STATUS_META[job!.status]
    const failed = rowFailed(row)
    const kind = wf ? `${workflowSource(wf)} · ${wf.trigger_kind === 'schedule' ? '定时' : '手动'}` : TOPIC_LABELS[job!.topic] ?? '后台任务'
    const open = expanded === id
    return (
      <div key={`${row.kind}:${id}`} className="group rounded-2xl transition-colors hover:bg-[var(--mrd-bg-subtle)]" style={failed ? { backgroundColor: 'var(--mrd-danger-soft)' } : undefined}>
        <div className="flex items-center gap-3 px-3">
          <input type="checkbox" aria-label={`选择 ${title}`} checked={selected.has(id)} disabled={!ready} onChange={() => toggle(id)} />
          <button type="button" aria-expanded={open} onClick={() => setExpanded(open ? null : id)} className="grid min-w-0 flex-1 cursor-pointer grid-cols-[minmax(0,1fr)_auto] items-center gap-x-4 gap-y-0.5 py-2.5 text-left text-xs md:grid-cols-[minmax(0,15rem)_minmax(0,1fr)_auto]">
            <span className="min-w-0">
              <span className="block truncate font-semibold">{title}</span>
              {kind !== title && <span className="block truncate text-[11px]" style={{ color: 'var(--mrd-text-tertiary)' }}>{kind}</span>}
            </span>
            <span className="col-span-2 row-start-2 flex min-w-0 items-baseline gap-2 md:col-span-1 md:row-start-auto">
              {(wf?.status ?? job?.status) !== 'succeeded' && <span className="shrink-0 font-medium" style={{ color: meta.color }}>{meta.label}</span>}
              <span className="min-w-0 truncate" style={failed ? undefined : { color: 'var(--mrd-text-secondary)' }}>{rowOutcome(row)}</span>
            </span>
            <span className="col-start-2 row-start-1 shrink-0 text-right font-mono text-[11px] md:col-start-auto md:row-start-auto" style={{ color: 'var(--mrd-text-tertiary)' }}>
              {clock(rowEnd(row))}
              <span className="block">{duration(Date.parse(rowEnd(row)) - Date.parse(rowStart(row)))}</span>
            </span>
          </button>
          {(job?.status === 'dead_letter' || job?.status === 'cancelled') && !RECORD_ONLY_TOPICS.includes(job.topic) && <Button size="sm" disabled={retrying} onClick={() => onRetry(id)}><RotateCcwIcon size={12} /> 重试</Button>}
        </div>
        {open && <div className="wrap-anywhere px-3 pb-4 text-xs sm:pl-10">
          {wf ? <WorkflowTimeline run={wf} rerun={() => rerun.mutate(wf.workflow_id)} rerunning={rerun.isPending} /> : job && <OutboxDetails job={job} />}
        </div>}
      </div>
    )
  }
  return (
    <section className="space-y-3">
      <div className="flex flex-wrap items-center gap-2">
        <Segmented label="任务来源" value={source} options={SOURCES.map(([value, label]) => ({ value, label }))} onChange={(value) => { setSource(value); setFilter('all'); setPage(1); clear() }} />
        <div className="w-32">
          <GlassSelect ariaLabel="状态筛选" value={filter} options={HISTORY_FILTERS.map(([value, label]) => ({ value, label }))} onChange={(value) => { setFilter(value as Filter); setPage(1); clear() }} />
        </div>
        <div className="ml-auto flex items-center gap-2">
          {selected.size > 0 ? <>
            <Button onClick={clear}>取消</Button>
            <Button variant={confirm ? 'danger' : 'danger-soft'} disabled={remove.isPending || !ready} onClick={() => confirm ? remove.mutate() : setConfirm(true)}>{confirm ? '确认删除' : '删除'} {selected.size} 条</Button>
          </> : <>
            {rows.length > 0 && <Button variant="ghost" disabled={!ready} onClick={() => setSelected(new Set(rows.map(rowId)))}>全选本页</Button>}
            <Button onClick={() => setCleanupOpen(true)}><TrashIcon size={13} /> 清理</Button>
          </>}
        </div>
      </div>
      <div className="mrd-surface rounded-[24px] p-2">
        {query.isError ? <p className="p-3 text-xs">任务记录暂时无法读取。<button type="button" className="ml-2 cursor-pointer underline" onClick={() => void query.refetch()}>重试</button></p>
          : rows.length === 0 ? <p className="py-10 text-center text-xs" style={{ color: 'var(--mrd-text-tertiary)' }}>{query.isLoading ? '正在读取任务记录…' : '没有符合条件的记录'}</p>
          : groupRows(rows).map(({ day, entries }) => (
            <div key={day}>
              <h3 className="px-3 pb-1 pt-3 text-[11px] font-medium" style={{ color: 'var(--mrd-text-tertiary)' }}>{day}</h3>
              {entries.map((entry) => {
                if (entry.length === 1) return historyRow(entry[0])
                const id = rowId(entry[0])
                const open = openQuiet.has(id)
                return (
                  <div key={`quiet:${id}`}>
                    <button type="button" aria-expanded={open} onClick={() => setOpenQuiet((prev) => { const next = new Set(prev); if (open) next.delete(id); else next.add(id); return next })} className="flex w-full cursor-pointer items-center gap-3 rounded-2xl px-3 py-2 text-left text-xs transition-colors hover:bg-[var(--mrd-bg-subtle)]" style={{ color: 'var(--mrd-text-tertiary)' }}>
                      <ChevronRightIcon size={13} className={`w-4 shrink-0 transition-transform ${open ? 'rotate-90' : ''}`} />
                      <span className="min-w-0 flex-1 truncate">{entry.length} 次例行运行，没有变化</span>
                      <span className="shrink-0 font-mono text-[11px]">{[...new Set([clock(rowEnd(entry[entry.length - 1])), clock(rowEnd(entry[0]))])].join(' – ')}</span>
                    </button>
                    {open && entry.map(historyRow)}
                  </div>
                )
              })}
            </div>
          ))}
      </div>
      <Pager page={page} pageSize={PAGE_SIZE} total={query.data?.total ?? 0} onChange={(next) => { setPage(next); clear() }} />
      <RecordCleanupDialog key={source} open={cleanupOpen} scope={`task-history-${source}`} statusOptions={CLEANUP_STATUSES} defaultStatuses={['succeeded']} cleanup={(body) => cleanupHistory(source, body)} onClose={() => setCleanupOpen(false)} onDone={(n) => { setCleanupOpen(false); clear(); setPage(1); refresh(); notify({ kind: 'ok', text: `已清理 ${n} 条任务记录。` }) }} />
    </section>
  )
}

function OutboxDetails({ job }: { job: OutboxJobRecord }) {
  const summary = scanReport(job)
  const loadAudit = summary !== null && !Array.isArray(summary.items)
  const detail = useQuery({
    queryKey: ['outbox-job', job.id, job.updated_at],
    queryFn: () => fetchOutboxJob(job.id),
    enabled: loadAudit,
    staleTime: 60_000,
  })
  if (loadAudit && detail.isPending) return <p className="text-xs">正在读取整理明细…</p>
  if (loadAudit && detail.isError && !detail.data) return <p className="text-xs">暂时无法读取整理明细。<button type="button" className="ml-2 cursor-pointer underline" onClick={() => void detail.refetch()}>重试</button></p>
  const report = scanReport(detail.data ?? job)
  return report ? <>
    {report.notices.map((note) => <p key={note} className="text-[11px]">{note}</p>)}
    <OrganizeAuditTable rows={(report.items ?? []).map(outcomeToAuditRow)} emptyMessage="这次任务没有处理任何文件。" />
  </> : <p className="whitespace-pre-wrap break-words text-[11px]">{job.topic === 'media.delete' ? jobDetails(job) : (job.last_error ?? jobDetails(job))}</p>
}

function WorkflowTimeline({ run, rerun, rerunning }: { run: WorkflowRunWithWorkflow; rerun: () => void; rerunning: boolean }) {
  const query = useQuery({ queryKey: ['workflows', 'run', run.id], queryFn: () => fetchWorkflowRun(run.id) })
  const detail = query.data
  const labels = new Map(detail?.graph?.nodes?.map((node) => [node.id, node.label]))
  const nodeStatus: Record<string, string> = { running: '执行中', succeeded: '成功', failed_fatal: '失败', cancelled: '已取消', skipped: '未触发或已停用' }
  return <div className="space-y-2 border-l pl-3" style={{ borderColor: 'var(--mrd-border-subtle)' }}>
    {query.isLoading && <p>正在读取步骤…</p>}
    {query.isError && <p>未能读取运行详情。</p>}
    {detail && detail.nodes.length === 0 && <p>本次运行没有执行节点。</p>}
    {detail?.nodes.map((node) => <div key={node.id} className="rounded-xl p-2" style={{ backgroundColor: 'var(--mrd-bg-subtle)' }}>
      <p className="font-medium">{labels.get(node.node_id) ?? node.node_id} · {nodeStatus[node.status] ?? node.status}{node.duration_ms != null && ` · ${node.duration_ms < 1000 ? `${node.duration_ms} 毫秒` : duration(node.duration_ms)}`}{node.attempts > 1 && ` · 尝试 ${node.attempts} 次`}</p>
      <p className="break-words" style={{ color: 'var(--mrd-text-secondary)' }}>{node.error_message ?? node.outputs_json.summary ?? (node.progress?.total ? `已处理 ${node.progress.done} / ${node.progress.total}` : '')}</p>
    </div>)}
    {!!detail?.logs.length && <details><summary className="cursor-pointer">查看日志</summary><ul className="mt-1 max-h-48 space-y-1 overflow-auto">{detail.logs.map((log) => <li key={log.id}>{new Date(log.created_at).toLocaleTimeString()} · {log.message}</li>)}</ul></details>}
    <div className="flex gap-3 pt-1" style={{ color: 'var(--mrd-accent)' }}>
      <Link to="/automation/workflows/$id" params={{ id: run.workflow_id }}>打开画布</Link>
      <button type="button" disabled={rerunning} className="cursor-pointer disabled:opacity-50" onClick={rerun}>再次运行</button>
    </div>
  </div>
}
