import { useEffect } from 'react'
import { useQuery, useQueryClient } from '@tanstack/react-query'
import {
  fetchAcquisitions,
  fetchAllWorkflowRuns,
  fetchOutboxJobs,
  subscribeServerEvents,
  type OutboxJobRecord,
  type OutboxListResponse,
  type WorkflowRunsGlobalPage,
} from './api'

const ACTIVE_STATUSES = 'pending,running,failed_retry'

export const activeRunsKey = ['tasks', 'active-workflows']
export const activeDownloadsKey = ['tasks', 'active-downloads']

export const TOPIC_LABELS: Record<string, string> = {
  'media.scan': '扫描与整理',
  'media.probe_batch': '媒体探测',
  'media.sync_strm': '补写 STRM',
  'library.convert': '分享转存',
  'library.delete': '删除影视资源',
  'media.refresh_metadata': '刷新元数据',
  'media.subtitle_fill': '补齐简中字幕',
  'media.subtitle_download': '下载字幕到本地',
  'system.database_cleanup': '数据清理',
  'account.relink': '找回网盘文件',
  'organize.reidentify': '重新识别',
  'organize.rollback': '撤回整理',
  'plugin.task': '插件定时任务',
  'p115.upload': '上传 / 秒传至 115',
  'p115.rapid': '115 秒传入库',
  'share.patrol': '分享失效巡检',
  'share.purge': '清理失效分享',
  'share.convert': '分享批量转存',
  'media.delete': '删除影视资源',
}

/** Records of work done elsewhere; there is nothing to run again. */
export const RECORD_ONLY_TOPICS = ['media.delete']

export function jobTitle(job: OutboxJobRecord): string {
  const label = job.payload?.label
  return typeof label === 'string' && label ? label : (TOPIC_LABELS[job.topic] ?? job.topic)
}

/** Everything that is queued or running, kept live by `useTaskEvents`. */
export function useActiveTasks() {
  const jobs = useQuery({
    queryKey: ['tasks', 'active'],
    queryFn: () => fetchOutboxJobs({ status: ACTIVE_STATUSES, pageSize: 50 }),
  })
  const runs = useQuery({
    queryKey: activeRunsKey,
    queryFn: () => fetchAllWorkflowRuns({ status: 'pending,running', pageSize: 50 }),
    refetchInterval: 15_000,
  })
  const downloads = useQuery({
    queryKey: activeDownloadsKey,
    queryFn: () => fetchAcquisitions(),
    select: (rows) => rows.filter((a) => a.status === 'downloading'),
  })
  return { jobs, runs, downloads }
}

export function useTaskEvents() {
  const queryClient = useQueryClient()

  useEffect(
    () =>
      subscribeServerEvents({
        onOutboxUpdated: (job) => {
          if (job.status === 'succeeded') void queryClient.invalidateQueries({ queryKey: ['cinema', 'home'] })
          if (job.topic === 'system.database_cleanup' && ['succeeded', 'dead_letter', 'cancelled'].includes(job.status)) {
            void queryClient.invalidateQueries({ queryKey: ['database-cleanup'] })
          }
          if (job.topic === 'media.probe_batch') {
            void queryClient.invalidateQueries({ queryKey: ['settings', 'media-probe'] })
          }
          if (job.topic === 'library.delete' && ['succeeded', 'dead_letter', 'cancelled'].includes(job.status)) {
            void queryClient.invalidateQueries({ queryKey: ['library-preview'] })
            void queryClient.invalidateQueries({ queryKey: ['cinema', 'home'] })
          }
          void queryClient.invalidateQueries({ queryKey: ['tasks', 'active'] })
          void queryClient.invalidateQueries({ predicate: ({ queryKey: key }) =>
            key[0] === 'tasks' && key[1] === 'history' && key[2] !== 'workflow',
          })
        },
        onAcquisitionUpdated: () => void queryClient.invalidateQueries({ queryKey: activeDownloadsKey }),
        onOutboxProgress: ({ id, progress }) =>
          queryClient.setQueryData<OutboxListResponse>(['tasks', 'active'], (prev) =>
            prev
              ? { ...prev, jobs: prev.jobs.map((j) => (j.id === id ? { ...j, progress } : j)) }
              : prev,
          ),
        onWorkflowRun: (ev) => {
          if (ev.status === 'succeeded') void queryClient.invalidateQueries({ queryKey: ['cinema', 'home'] })
          void queryClient.invalidateQueries({ queryKey: activeRunsKey })
          void queryClient.invalidateQueries({ predicate: ({ queryKey: key }) =>
            key[0] === 'tasks' && key[1] === 'history' && key[2] !== 'outbox',
          })
        },
        onWorkflowProgress: ({ run_id, progress }) =>
          queryClient.setQueryData<WorkflowRunsGlobalPage>(activeRunsKey, (prev) => prev && ({
            ...prev, items: prev.items.map((run) => run.id === run_id ? { ...run, progress } : run),
          })),
        onResync: () => void queryClient.invalidateQueries({ queryKey: ['tasks'] }),
        onConnected: () => void queryClient.invalidateQueries({ queryKey: ['tasks'] }),
      }),
    [queryClient],
  )
}
