import { useQuery } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import { AppShell } from '../components/AppShell'
import {
  AccountsCard,
  Card,
  CpuCard,
  DisksCard,
  LibraryTotals,
  MemoryCard,
  formatUptime,
  useSystemUsage,
} from '../components/DashboardCards'
import { ArrowRightIcon } from '../components/Icons'
import { EmptyCinemaState } from '../components/MediaCards'
import { PosterRail } from '../components/PosterRail'
import {
  fetchCinemaHome,
  fetchLibraryPreviewLibraries,
  fetchOrganizeLogs,
  fetchOverview,
  formatBytes,
  type SessionUserInfo,
} from '../lib/api'
import { jobTitle, useActiveTasks, useTaskEvents } from '../lib/tasks'

export function OverviewPage({ user }: { user: SessionUserInfo }) {
  useTaskEvents()
  const homeQuery = useQuery({ queryKey: ['cinema', 'home'], queryFn: fetchCinemaHome })
  const home = homeQuery.data
  const overview = useQuery({ queryKey: ['system', 'overview'], queryFn: fetchOverview }).data
  const usage = useSystemUsage()
  const issues = useIssues()
  const tasks = useRunningTasks()

  const count = (value: number | undefined) => value?.toLocaleString('zh-CN') ?? '—'
  const [size, sizeUnit] = overview ? formatBytes(overview.media_bytes).split(' ') : ['—']

  return (
    <AppShell
      user={user}
      title="概览仪表盘"
      subtitle={overview && usage ? `v${overview.version} · 已运行 ${formatUptime(usage.uptime_secs)}` : undefined}
    >
      <div className="space-y-4">
        <LibraryTotals
          items={[
            { label: '电影', value: count(home?.stats.movies), to: '/library-preview' },
            { label: '剧集', value: count(home?.stats.series), to: '/library-preview' },
            { label: '动画', value: count(home?.stats.anime), to: '/library-preview' },
            { label: '媒体库', value: count(overview?.libraries.length), to: '/libraries' },
            { label: '总容量', value: size, unit: sizeUnit, to: '/library-preview' },
          ]}
        />

        <div className="grid gap-4 md:grid-cols-2 xl:grid-cols-3">
          <CpuCard usage={usage} />
          <MemoryCard usage={usage} />
          <AccountsCard
            accounts={overview?.storage_accounts}
            traffic={usage?.account_traffic}
            className="md:col-span-2 xl:col-span-1"
          />
        </div>

        <div className="flex flex-wrap gap-4 empty:hidden *:grow *:basis-72">
          {issues.length > 0 ? (
            <Card title="待处理">
              <div className="-mx-2.5 -my-1">
                {issues.map((issue) => (
                  <Link
                    key={issue.text}
                    to={issue.to}
                    search={issue.search}
                    className="group flex items-center gap-2.5 rounded-xl px-2.5 py-2 text-xs transition-colors hover:bg-[var(--mrd-bg-subtle)]"
                  >
                    <span className="h-1.5 w-1.5 shrink-0 rounded-full" style={{ backgroundColor: issue.color }} />
                    <span className="min-w-0 flex-1 wrap-anywhere">{issue.text}</span>
                    <ArrowRightIcon
                      size={13}
                      className="shrink-0 opacity-40 transition-[opacity,transform] group-hover:translate-x-0.5 group-hover:opacity-100"
                    />
                  </Link>
                ))}
              </div>
            </Card>
          ) : null}
          {tasks.length > 0 ? (
            <Card title="进行中" to="/tasks">
              <div className="space-y-3">
                {tasks.slice(0, 5).map((task) => (
                  <div key={task.id} className="space-y-1.5">
                    <div className="flex items-baseline justify-between gap-3 text-xs">
                      <span className="truncate font-medium">{task.title}</span>
                      {task.ratio !== null ? (
                        <span className="shrink-0 tabular-nums" style={{ color: 'var(--mrd-text-tertiary)' }}>
                          {Math.round(task.ratio * 100)}%
                        </span>
                      ) : null}
                    </div>
                    <div className="h-1 overflow-hidden rounded-full" style={{ backgroundColor: 'var(--mrd-bg-subtle)' }}>
                      <div
                        className={`h-full origin-left rounded-full transition-transform duration-500 ${task.ratio === null ? 'mrd-idle-bar' : ''}`}
                        style={{
                          backgroundColor: 'var(--mrd-accent)',
                          transform: `scaleX(${Math.max(task.ratio ?? 1, 0.02)})`,
                        }}
                      />
                    </div>
                  </div>
                ))}
              </div>
            </Card>
          ) : null}
          {usage && usage.disks.length > 0 ? <DisksCard disks={usage.disks} /> : null}
        </div>

        {homeQuery.isPending ? (
          <div className="mt-8 flex gap-4 overflow-hidden" aria-hidden>
            {Array.from({ length: 10 }, (_, i) => (
              <div
                key={i}
                className="aspect-[2/3] w-[clamp(6.75rem,29vw,9.5rem)] shrink-0 animate-pulse rounded-[20px]"
                style={{ backgroundColor: 'var(--mrd-bg-subtle)' }}
              />
            ))}
          </div>
        ) : homeQuery.isError ? (
          <p className="py-16 text-center text-xs" style={{ color: 'var(--mrd-text-secondary)' }}>
            片库暂时无法读取。
            <button type="button" className="ml-2 cursor-pointer underline" onClick={() => void homeQuery.refetch()}>
              重试
            </button>
          </p>
        ) : home && home.recently_added.length > 0 ? (
          <section className="pt-4">
            <h2 className="mb-1 text-base font-semibold tracking-tight">最近入库</h2>
            <PosterRail cards={home.recently_added} />
          </section>
        ) : (
          <EmptyCinemaState needsAccount={overview?.storage_accounts.length === 0} />
        )}
      </div>
    </AppShell>
  )
}

/**
 * What needs the admin, read from the database only: the doctor probes every 115 account,
 * which is too much to spend on opening the home page. Accounts have a card of their own.
 */
function useIssues() {
  const { jobs } = useActiveTasks()
  const overview = useQuery({ queryKey: ['system', 'overview'], queryFn: fetchOverview }).data
  const libraries = useQuery({ queryKey: ['library-preview', 'libraries'], queryFn: fetchLibraryPreviewLibraries }).data
  const manual =
    useQuery({ queryKey: ['organize', 'logs', 'home'], queryFn: () => fetchOrganizeLogs({ pageSize: 1 }) }).data
      ?.status_counts.needs_manual_fix ?? 0

  const danger = 'var(--mrd-danger)'
  const warning = 'var(--mrd-warning)'
  const issues: { to: '/library-preview' | '/organize' | '/tasks' | '/doctor'; text: string; color: string; search?: { status: 'failed' } }[] = []
  if (overview && !overview.database_ok) issues.push({ to: '/doctor', text: '数据库连接异常', color: danger })
  const failed = (jobs.data?.stats.dead_letter ?? 0) + (jobs.data?.stats.needs_manual_fix ?? 0)
  if (failed > 0) issues.push({ to: '/tasks', search: { status: 'failed' }, text: `${failed} 个任务失败`, color: danger })
  if (manual > 0) issues.push({ to: '/organize', text: `${manual} 个文件等待人工匹配`, color: warning })
  const expired = (libraries ?? []).reduce((sum, l) => sum + l.expired_titles, 0)
  if (expired > 0) issues.push({ to: '/library-preview', text: `${expired} 部作品的分享已失效`, color: warning })
  return issues
}

function useRunningTasks() {
  const { jobs, runs, downloads } = useActiveTasks()
  const share = (done: number, total: number) => (total > 0 ? Math.min(1, done / total) : null)
  return [
    ...(downloads.data ?? []).map((a) => ({
      id: a.id,
      title: a.subscription_title ?? a.release_name,
      ratio: a.progress > 0 ? Math.min(1, a.progress / 100) : null,
    })),
    ...(runs.data?.items ?? []).map((run) => ({
      id: run.id,
      title: run.workflow_name,
      ratio: run.progress ? share(run.progress.done, run.progress.total) : null,
    })),
    ...(jobs.data?.jobs ?? []).map((job) => ({
      id: job.id,
      title: jobTitle(job),
      ratio: job.progress ? share(job.progress.done, job.progress.total) : null,
    })),
  ]
}
