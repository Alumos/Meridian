import { useEffect, useState, type ReactNode } from 'react'
import {
  keepPreviousData,
  useMutation,
  useQuery,
  useQueryClient,
  type QueryClient,
} from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import { AnimatePresence, motion } from 'motion/react'
import { Button, LinkButton } from '../components/Button'
import { AppShell } from '../components/AppShell'
import { Dialog } from '../components/Dialog'
import { notify, type Notice } from '../components/Toaster'
import { GlassSelect } from '../components/GlassSelect'
import { Pager } from '../components/Pager'
import { RecordCleanupDialog } from '../components/RecordCleanupDialog'
import { VersionQualityTab } from '../components/VersionQualityTab'
import {
  ArrowRightIcon,
  CheckIcon,
  CopyIcon,
  HistoryIcon,
  PlusIcon,
  RefreshIcon,
  SearchIcon,
  SlidersIcon,
  SparklesIcon,
  TrashIcon,
} from '../components/Icons'
import { describeLogBatch } from '../components/OrganizeAuditTable'
import { LOG_GRID, OrganizeLogGroups } from '../components/OrganizeLogGroups'
import { Segmented } from '../components/Segmented'
import { mediaKindLabel } from '../lib/format'
import {
  ApiClientError,
  aiIdentifyOrganizeLog,
  cleanupOrganizeLogs,
  deleteOrganizeLogs,
  createRecognitionRule,
  type AiLogSuggestion,
  deleteRecognitionRule,
  fetchOrganizeLogGroups,
  fetchRecognitionRules,
  previewMediaParse,
  reidentifyOrganizeLog,
  parseWorkReference,
  rollbackOrganizeLog,
  batchReidentifyOrganizeLogs,
  batchRollbackOrganizeLogs,
  LOG_BATCH_TOPICS,
  subscribeServerEvents,
  type LogBatchReport,
  type OutboxJobRecord,
  updateRecognitionRule,
  type CandidateMatchItem,
  type OrganizeLogRecord,
  type ParsePreviewResult,
  type RecognitionRuleRecord,
  type RuleStage,
  type SessionUserInfo,
} from '../lib/api'

type OrganizeTab = 'logs' | 'versions' | 'rules'

const LOG_PAGE_SIZE = 30

const ACTIVE_JOB = new Set(['pending', 'running', 'failed_retry'])

function refreshLogData(queryClient: QueryClient) {
  void queryClient.invalidateQueries({ queryKey: ['organize', 'logs'] })
  void queryClient.invalidateQueries({ queryKey: ['media', 'search'] })
  void queryClient.invalidateQueries({ queryKey: ['libraries'] })
}

/** The notice for a finished batch task over organize logs. */
function logBatchNotice(job: OutboxJobRecord): Notice {
  const label = typeof job.payload.label === 'string' ? job.payload.label : '批量处理'
  const report = job.result_summary as LogBatchReport | null
  if (job.status === 'cancelled') return { kind: 'ok', text: `${label}已停止${report ? `：${describeLogBatch(report)}` : ''}` }
  if (job.last_error || !report) return { kind: 'err', text: `${label}失败：${job.last_error ?? '未知错误'}` }
  const first = report.failures[0]
  return first
    ? { kind: 'err', text: `${label}：${describeLogBatch(report)}。${first.file_name}：${first.error}` }
    : { kind: 'ok', text: `${label}完成：${describeLogBatch(report)}` }
}

const LOG_STATUS_OPTIONS: { value: string; label: string }[] = [
  { value: '', label: '全部' },
  { value: 'indexed', label: '已入库' },
  { value: 'needs_manual_fix', label: '待人工匹配' },
  { value: 'duplicate', label: '洗版/重复跳过' },
  { value: 'skipped_inferior', label: '已有更优版本' },
  { value: 'skipped_unsupported', label: '不支持格式' },
  { value: 'reverted', label: '已撤回' },
  { value: 'deduplicated', label: '已清理副本' },
  { value: 'failed_retry', label: '失败' },
]

const LOG_CLEANUP_STATUSES = LOG_STATUS_OPTIONS.filter((o) => o.value)

const SAMPLE_FILENAMES = [
  {
    label: '电影 (杜比视界)',
    file_name: 'Dune.Part.Two.2024.2160p.WEB-DL.DV.HEVC.mkv',
    parent_dir: 'Dune Part Two (2024)',
    grandparent_dir: '精选电影',
  },
  {
    label: '双年份电影',
    file_name: '1917.2019.1080p.BluRay.x264.mkv',
    parent_dir: '1917 (2019)',
    grandparent_dir: '战争电影',
  },
  {
    label: '动画多集字幕组',
    file_name: '[VCB-Studio] Frieren [01][Ma10p_1080p][x265_flac].mkv',
    parent_dir: 'Season 1',
    grandparent_dir: '葬送的芙莉莲 (2023)',
  },
  {
    label: '剧集单集',
    file_name: 'Severance.S02E03.Who.Is.Alive.2160p.ATVP.WEB-DL.DDP5.1.Atmos.H.265.mkv',
    parent_dir: 'Season 02',
    grandparent_dir: '人生切割术',
  },
]

function ruleStageLabel(stage: RuleStage): string {
  switch (stage) {
    case 'exclude':
      return '屏蔽过滤'
    case 'shield':
      return '词法遮罩'
    case 'replace':
      return '标题替换'
    case 'episode_offset':
      return '集数偏移'
  }
}

export function OrganizePage({ user }: { user: SessionUserInfo }) {
  const [activeTab, setActiveTab] = useState<OrganizeTab>('logs')

  const tabs: { value: OrganizeTab; label: string; icon: ReactNode }[] = [
    { value: 'logs', label: '整理日志与人工纠偏', icon: <HistoryIcon size={14} /> },
    { value: 'versions', label: '版本与重复', icon: <CopyIcon size={14} /> },
    { value: 'rules', label: '规则与分词试跑台', icon: <SlidersIcon size={14} /> },
  ]

  return (
    <AppShell
      user={user}
      title="入库与整理"
      headerActions={
        <LinkButton variant="primary" to="/libraries">
          <span>前往媒体库发起扫描</span>
          <ArrowRightIcon size={14} />
        </LinkButton>
      }
    >
      <div className="space-y-5">
        <Segmented
          tabs
          tone="plain"
          label="入库与整理工作区"
          value={activeTab}
          options={tabs}
          onChange={setActiveTab}
        />

        <div key={activeTab} className="mrd-rise">
          {activeTab === 'logs' && <OrganizeLogsTab />}
          {activeTab === 'versions' && <VersionQualityTab />}
          {activeTab === 'rules' && <RulesAndParseBenchTab />}
        </div>
      </div>
    </AppShell>
  )
}

type LogSelectionScope = { status?: string; q?: string; count: number }

function OrganizeLogsTab() {
  const queryClient = useQueryClient()
  const [statusFilter, setStatusFilter] = useState('')
  const [logSearch, setLogSearch] = useState('')
  const [reidentifyTarget, setReidentifyTarget] = useState<OrganizeLogRecord | null>(null)
  const [selectedLogIds, setSelectedLogIds] = useState<Set<string>>(() => new Set())
  const [batchReidentifyOpen, setBatchReidentifyOpen] = useState(false)
  const [selectAllMatching, setSelectAllMatching] = useState(false)
  const [pendingScope, setPendingScope] = useState<LogSelectionScope | null>(null)
  const [confirmBatchRollback, setConfirmBatchRollback] = useState(false)

  const [logPage, setLogPage] = useState(1)
  const [searchTerm, setSearchTerm] = useState('')
  const [confirmDeleteLogs, setConfirmDeleteLogs] = useState(false)
  const [cleanupOpen, setCleanupOpen] = useState(false)

  useEffect(() => {
    const timer = window.setTimeout(() => {
      setSearchTerm(logSearch.trim())
      setLogPage(1)
      setSelectedLogIds(new Set())
      setSelectAllMatching(false)
    }, 300)
    return () => window.clearTimeout(timer)
  }, [logSearch])

  const logsQuery = useQuery({
    queryKey: ['organize', 'logs', statusFilter, searchTerm, logPage],
    queryFn: () =>
      fetchOrganizeLogGroups({
        status: statusFilter || undefined,
        q: searchTerm || undefined,
        page: logPage,
        pageSize: LOG_PAGE_SIZE,
      }),
    placeholderData: keepPreviousData,
  })

  const logPageEmpty = logPage > 1 && logsQuery.data?.groups.length === 0
  useEffect(() => {
    if (logPageEmpty) setLogPage((p) => p - 1)
  }, [logPageEmpty])

  const changeLogPage = (next: number) => {
    setLogPage(next)
    setSelectAllMatching(false)
    setSelectedLogIds(new Set())
    setConfirmBatchRollback(false)
    setConfirmDeleteLogs(false)
  }

  const deleteLogsMutation = useMutation({
    mutationFn: () => deleteOrganizeLogs([...selectedLogIds]),
    onSuccess: (res) => {
      setConfirmDeleteLogs(false)
      setSelectedLogIds(new Set())
      notify({ kind: 'ok', text: `已删除 ${res.deleted} 条整理记录。` })
      void queryClient.invalidateQueries({ queryKey: ['organize', 'logs'] })
    },
    onError: (err) => {
      setConfirmDeleteLogs(false)
      notify({ kind: 'err', text: err instanceof Error ? err.message : '删除失败。' })
    },
  })

  useEffect(
    () =>
      subscribeServerEvents({
        onOutboxUpdated: (job) => {
          if (!LOG_BATCH_TOPICS.includes(job.topic) || ACTIVE_JOB.has(job.status)) return
          refreshLogData(queryClient)
          notify(logBatchNotice(job))
        },
      }),
    [queryClient],
  )

  /** A batch runs in the background; its result arrives through the task events above. */
  const batchQueued = (job: OutboxJobRecord) => {
    setSelectAllMatching(false)
    setSelectedLogIds(new Set())
    notify({ kind: 'ok', text: `已开始${job.payload.label}，进度见「任务记录」。` })
  }

  const batchRollbackMutation = useMutation({
    mutationFn: () => batchRollbackOrganizeLogs([...selectedLogIds]),
    onSuccess: (job) => {
      setConfirmBatchRollback(false)
      batchQueued(job)
    },
    onError: (err) => {
      setConfirmBatchRollback(false)
      notify({ kind: 'err', text: err instanceof Error ? err.message : '批量撤回失败。' })
    },
  })

  const toggleLogSelected = (id: string) => {
    setConfirmDeleteLogs(false)
    setSelectAllMatching(false)
    setSelectedLogIds((prev) => {
      const next = new Set(prev)
      if (next.has(id)) next.delete(id)
      else next.add(id)
      return next
    })
  }

  /** Selects `ids`, or clears them when they are all selected already. */
  const toggleAllLogs = (ids: string[]) => {
    setConfirmDeleteLogs(false)
    setSelectAllMatching(false)
    setSelectedLogIds((prev) => {
      const next = new Set(prev)
      const clear = ids.every((id) => prev.has(id))
      for (const id of ids) {
        if (clear) next.delete(id)
        else next.add(id)
      }
      return next
    })
  }

  const rollbackMutation = useMutation({
    mutationFn: (id: string) => rollbackOrganizeLog(id),
    onSuccess: () => {
      notify({ kind: 'ok', text: '已撤回该条入库记录，对应索引（及云端移动文件）已尝试还原。' })
      void queryClient.invalidateQueries({ queryKey: ['organize', 'logs'] })
      void queryClient.invalidateQueries({ queryKey: ['media', 'search'] })
      void queryClient.invalidateQueries({ queryKey: ['libraries'] })
    },
    onError: (err) => {
      notify({
        kind: 'err',
        text: err instanceof ApiClientError ? err.message : '撤回失败，请稍后重试。',
      })
    },
  })

  const logGroups = logsQuery.data?.groups ?? []
  const counts = logsQuery.data?.status_counts ?? {}
  const totalLogs = logsQuery.data?.total_logs ?? 0
  const pendingCount = counts['needs_manual_fix'] ?? 0
  const allCount = Object.values(counts).reduce((n, v) => n + v, 0)
  const pageIds = logGroups.flatMap((g) => g.log_ids)
  const pageSelected = pageIds.length > 0 && pageIds.every((id) => selectedLogIds.has(id))

  return (
    <div className="space-y-4">
      <section className="mrd-surface rounded-2xl p-4 sm:p-5">
        <div className="flex flex-wrap items-center justify-between gap-3">
          <Segmented
            label="按状态筛选"
            value={statusFilter}
            onChange={(status) => {
              setStatusFilter(status)
              changeLogPage(1)
            }}
            options={LOG_STATUS_OPTIONS.map((opt) => ({
              ...opt,
              count: logsQuery.data ? (opt.value ? (counts[opt.value] ?? 0) : allCount) : undefined,
            }))}
          />

          <div className="flex flex-wrap items-center gap-2">
            <div className="relative w-full sm:w-64">
              <SearchIcon
                size={13}
                className="pointer-events-none absolute left-3 top-1/2 -translate-y-1/2 opacity-55"
              />
              <input
                type="text"
                value={logSearch}
                onChange={(e) => { setLogSearch(e.target.value); setSelectAllMatching(false) }}
                placeholder="筛选文件名、路径、片名或 TMDb…"
                className="mrd-input mrd-input-sm"
                style={{ paddingLeft: '2.15rem' }}
              />
            </div>
            <Button size="icon-sm" onClick={() => void logsQuery.refetch()} aria-label="刷新日志" title="刷新日志">
              <RefreshIcon size={14} className={logsQuery.isFetching ? 'animate-spin' : undefined} />
            </Button>
            <Button disabled={pageIds.length === 0} onClick={() => toggleAllLogs(pageIds)}>
              <CheckIcon size={13} />
              <span>{pageSelected ? '取消全选' : '全选本页'}</span>
            </Button>
            {pendingCount > 0 && <Button
              variant="tonal"
              onClick={() => { setPendingScope({ status: 'needs_manual_fix', count: pendingCount }); setBatchReidentifyOpen(true) }}
            ><SparklesIcon size={13} /> AI 批量纠偏 ({pendingCount})</Button>}
            <Button variant="danger-soft" onClick={() => setCleanupOpen(true)}>
              <TrashIcon size={13} />
              <span>清理</span>
            </Button>
          </div>
        </div>

        {logsQuery.isLoading ? (
          <div className={LOG_GRID}>
            {Array.from({ length: 18 }).map((_, i) => (
              <div
                key={i}
                className="mb-14 aspect-[2/3] animate-pulse rounded-xl"
                style={{ backgroundColor: 'var(--mrd-bg-subtle)' }}
              />
            ))}
          </div>
        ) : (
          <OrganizeLogGroups
            groups={logGroups}
            status={statusFilter || undefined}
            q={searchTerm || undefined}
            emptyMessage="暂无匹配的入库整理记录。你可以前往「媒体库目录」发起 Dry-Run 模拟预览或真实入库扫描，每条记录的重命名前后文件名、整理前后路径、TMDb 编号、分季依据与全剧总集数都会在此表格格式化呈现。"
            onReidentify={setReidentifyTarget}
            onRollback={(id) => rollbackMutation.mutate(id)}
            rollbackPending={rollbackMutation.isPending}
            selectedIds={selectedLogIds}
            onToggleSelect={toggleLogSelected}
            onToggleAll={toggleAllLogs}
          />
        )}
        <AnimatePresence>
        {(selectedLogIds.size > 0 || selectAllMatching) && (
          <motion.div
            initial={{ opacity: 0, y: 24, scale: 0.96 }}
            animate={{ opacity: 1, y: 0, scale: 1 }}
            exit={{ opacity: 0, y: 24, scale: 0.96 }}
            transition={{ type: 'spring', bounce: 0.25, duration: 0.45 }}
            className="sticky bottom-4 z-20 mx-auto flex w-fit max-w-full flex-wrap items-center gap-2 rounded-2xl border px-3 py-2 text-xs"
            style={{
              borderColor: 'var(--mrd-border-strong)',
              backgroundColor: 'var(--mrd-bg-popover)',
              boxShadow: 'var(--mrd-shadow-popover)',
            }}
          >
            <span className="px-1.5 font-medium tabular-nums">{selectAllMatching ? `已全选当前筛选的全部 ${totalLogs} 条` : `已选 ${selectedLogIds.size} 条`}</span>
            {!selectAllMatching && pageSelected && !logsQuery.isPlaceholderData && totalLogs > pageIds.length && (
              <button
                type="button"
                onClick={() => setSelectAllMatching(true)}
                className="cursor-pointer rounded-xl px-2 py-1.5 font-medium hover:underline"
                style={{ color: 'var(--mrd-accent)' }}
              >
                选中当前筛选全部 {totalLogs} 条
              </button>
            )}
            <Button variant="primary" onClick={() => setBatchReidentifyOpen(true)}>
              重新识别
            </Button>
            {!selectAllMatching && <>
            <Button
              variant={confirmBatchRollback ? 'danger' : 'danger-soft'}
              disabled={batchRollbackMutation.isPending}
              onClick={() =>
                confirmBatchRollback ? batchRollbackMutation.mutate() : setConfirmBatchRollback(true)
              }
            >
              {batchRollbackMutation.isPending ? '撤回中…' : confirmBatchRollback ? '确认撤回' : '撤回'}
            </Button>
            <Button
              variant={confirmDeleteLogs ? 'danger' : 'danger-soft'}
              disabled={deleteLogsMutation.isPending}
              title="只删除记录，不动文件"
              onClick={() =>
                confirmDeleteLogs ? deleteLogsMutation.mutate() : setConfirmDeleteLogs(true)
              }
            >
              {deleteLogsMutation.isPending ? '删除中…' : confirmDeleteLogs ? '确认删除记录' : '删除记录'}
            </Button>
            </>}
            <Button onClick={() => changeLogPage(logPage)}>
              取消选择
            </Button>
          </motion.div>
        )}
        </AnimatePresence>
        <Pager
          page={logPage}
          pageSize={LOG_PAGE_SIZE}
          total={logsQuery.data?.total ?? 0}
          onChange={changeLogPage}
        />
      </section>

      <RecordCleanupDialog
        open={cleanupOpen}
        scope="organize"
        statusOptions={LOG_CLEANUP_STATUSES}
        defaultStatuses={['reverted', 'deduplicated']}
        note="只删除记录，不动文件。删除后这些条目不能再撤回或重新识别，重复副本也不再进入清理计划。"
        cleanup={cleanupOrganizeLogs}
        onClose={() => setCleanupOpen(false)}
        onDone={(n) => {
          setCleanupOpen(false)
          notify({ kind: 'ok', text: `已清理 ${n} 条整理记录。` })
          changeLogPage(1)
          void queryClient.invalidateQueries({ queryKey: ['organize', 'logs'] })
        }}
      />

      <AnimatePresence>
        {batchReidentifyOpen && (
          <BatchReidentifyModal
            logIds={[...selectedLogIds]}
            selectAll={pendingScope ?? (selectAllMatching ? { status: statusFilter || undefined, q: searchTerm || undefined, count: totalLogs } : undefined)}
            defaultUseAi={pendingScope !== null}
            onClose={() => { setBatchReidentifyOpen(false); setPendingScope(null) }}
            onQueued={(job) => {
              setBatchReidentifyOpen(false)
              setPendingScope(null)
              batchQueued(job)
            }}
          />
        )}
        {reidentifyTarget && (
          <ReidentifyModal
            log={reidentifyTarget}
            onClose={() => setReidentifyTarget(null)}
            onCompleted={(msg) => {
              setReidentifyTarget(null)
              notify({ kind: 'ok', text: msg })
              void queryClient.invalidateQueries({ queryKey: ['organize', 'logs'] })
              void queryClient.invalidateQueries({ queryKey: ['media', 'search'] })
              void queryClient.invalidateQueries({ queryKey: ['libraries'] })
            }}
          />
        )}
      </AnimatePresence>
    </div>
  )
}

function BatchReidentifyModal({
  logIds,
  selectAll,
  defaultUseAi = false,
  onClose,
  onQueued,
}: {
  logIds: string[]
  selectAll?: LogSelectionScope
  defaultUseAi?: boolean
  onClose: () => void
  onQueued: (job: OutboxJobRecord) => void
}) {
  const [tmdbIdInput, setTmdbIdInput] = useState('')
  const [useAi, setUseAi] = useState(defaultUseAi)
  const [mediaKind, setMediaKind] = useState<'movie' | 'tv'>('tv')
  const [errorMsg, setErrorMsg] = useState<string | null>(null)

  const mutation = useMutation({
    mutationFn: () => {
      const work = parseWorkReference(tmdbIdInput)
      if (!work) throw new Error('请填写 TMDb ID，或 tt…、bgm-…、douban-… 形式的编号。')
      return batchReidentifyOrganizeLogs({
        ...(selectAll ? { select_all: true, status: selectAll.status, q: selectAll.q } : { ids: logIds }),
        use_ai: !tmdbIdInput.trim() && useAi,
        ...work,
        media_kind: mediaKind,
      })
    },
    onSuccess: onQueued,
    onError: (err) => {
      if (err instanceof ApiClientError) setErrorMsg(err.detail || err.message)
      else setErrorMsg(err instanceof Error ? err.message : '批量重新识别失败。')
    },
  })

  return (
    <Dialog
      onClose={onClose}
      title={`${defaultUseAi ? '批量纠偏' : '重新识别'} ${selectAll?.count ?? logIds.length} 条记录`}
      footer={
        <>
          <Button onClick={onClose}>取消</Button>
          <Button
            variant="primary"
            disabled={mutation.isPending}
            onClick={() => {
              setErrorMsg(null)
              mutation.mutate()
            }}
          >
            {mutation.isPending ? '提交中…' : '开始'}
          </Button>
        </>
      }
    >
      <div className="space-y-4">
        {selectAll && <p className="text-xs" style={{ color: 'var(--mrd-text-secondary)' }}>
          {defaultUseAi ? '涵盖所有页面的待人工匹配记录，以提交时的匹配范围为准。' : '涵盖当前筛选的所有页面，已移除的重复条目会跳过。'}
        </p>}
        {!defaultUseAi && <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
          <label className="space-y-1 text-xs">
            <span className="block font-medium">作品 ID</span>
            <input
              type="text"
              inputMode="numeric"
              value={tmdbIdInput}
              onChange={(e) => setTmdbIdInput(e.target.value)}
              placeholder="留空按规则识别"
              className="mrd-input"
            />
          </label>
          <div className="space-y-1 text-xs">
            <span className="block font-medium">媒体类型</span>
            <GlassSelect
              ariaLabel="媒体类型"
              value={mediaKind}
              onChange={(v) => setMediaKind(v === 'movie' ? 'movie' : 'tv')}
              options={[
                { value: 'movie', label: '电影' },
                { value: 'tv', label: '剧集 / 动画' },
              ]}
            />
          </div>
        </div>}
        {!tmdbIdInput.trim() && <label className="flex items-start gap-2 text-xs">
          <input className="mt-0.5" type="checkbox" checked={useAi} onChange={(e) => setUseAi(e.target.checked)} />
          <span>规则未命中时启用 AI 纠偏<span className="mt-1 block" style={{ color: 'var(--mrd-text-secondary)' }}>先按规则重新识别，仍拿不准的片名或分季才交给已配置的 AI；可复用的同剧判断不重复调用。</span></span>
        </label>}

        {errorMsg && (
          <p className="text-xs" style={{ color: 'var(--mrd-danger)' }}>
            {errorMsg}
          </p>
        )}
      </div>
    </Dialog>
  )
}

function ReidentifyModal({
  log,
  onClose,
  onCompleted,
}: {
  log: OrganizeLogRecord
  onClose: () => void
  onCompleted: (msg: string) => void
}) {
  const initialCandidates: [CandidateMatchItem, number][] = log.parse_snapshot?.top_candidates ?? []
  const firstCandidate = initialCandidates[0]?.[0]
  const [tmdbIdInput, setTmdbIdInput] = useState(
    firstCandidate ? firstCandidate.media_external_id : '',
  )
  const [mediaKind, setMediaKind] = useState<'movie' | 'tv'>(
    firstCandidate?.media_kind === 'movie' ? 'movie' : 'tv',
  )
  const [errorMsg, setErrorMsg] = useState<string | null>(null)
  const [aiResult, setAiResult] = useState<AiLogSuggestion | null>(null)
  const [aiError, setAiError] = useState<string | null>(null)

  const aiMutation = useMutation({
    mutationFn: () => aiIdentifyOrganizeLog(log.id),
    onSuccess: (suggestion) => {
      setAiError(null)
      setAiResult(suggestion)
      if (suggestion.tmdb_id) {
        setTmdbIdInput(String(suggestion.tmdb_id))
      }
      if (suggestion.media_kind === 'movie' || suggestion.media_kind === 'tv') {
        setMediaKind(suggestion.media_kind)
      }
    },
    onError: (err) => {
      if (err instanceof ApiClientError) {
        setAiError(err.detail || err.message)
      } else if (err instanceof Error) {
        setAiError(err.message)
      } else {
        setAiError('AI 分析失败，请检查系统设置中的 AI 接口配置。')
      }
    },
  })

  const mergedCandidates = (() => {
    const out: [CandidateMatchItem, number][] = []
    const seen = new Set<string>()
    for (const pair of [...(aiResult?.candidates ?? []), ...initialCandidates]) {
      const key = `${pair[0].media_kind}-${pair[0].media_external_id}`
      if (!seen.has(key)) {
        seen.add(key)
        out.push(pair)
      }
    }
    return out
  })()

  const mutation = useMutation({
    mutationFn: () => {
      const work = parseWorkReference(tmdbIdInput)
      if (!work || (work.tmdb_id === undefined && work.reference === undefined)) {
        throw new Error('请填写 TMDb ID，或 tt…、bgm-…、douban-… 形式的编号。')
      }
      return reidentifyOrganizeLog(log.id, {
        ...work,
        media_kind: mediaKind,
      })
    },
    onSuccess: (outcome) => {
      onCompleted(`已按 ${tmdbIdInput.trim()} 重新识别并处理「${outcome.title ?? outcome.file_name}」。`)
    },
    onError: (err) => {
      if (err instanceof ApiClientError) {
        setErrorMsg(err.detail || err.message)
      } else if (err instanceof Error) {
        setErrorMsg(err.message)
      } else {
        setErrorMsg('重新识别失败。')
      }
    },
  })

  return (
    <Dialog
      onClose={onClose}
      width="lg"
      title="指定作品并重新入库"
      subtitle={<span className="font-mono text-[11px] wrap-anywhere">{log.source_path}</span>}
      footer={
        <>
          <Button onClick={onClose}>取消</Button>
          <Button
            variant="primary"
            disabled={mutation.isPending}
            onClick={() => {
              setErrorMsg(null)
              mutation.mutate()
            }}
          >
            {mutation.isPending ? '刮削与入库中…' : '确认并重跑'}
          </Button>
        </>
      }
    >
      <div className="space-y-4">
        <div
          className="flex flex-wrap items-center justify-between gap-3 rounded-2xl border p-3"
          style={{
            backgroundColor: 'var(--mrd-bg-subtle)',
            borderColor: 'var(--mrd-border-subtle)',
          }}
        >
          <div className="flex items-center gap-2 text-xs">
            <SparklesIcon size={15} style={{ color: 'var(--mrd-accent)' }} />
            <span style={{ color: 'var(--mrd-text-secondary)' }}>
              片名含歧义或常规规则拿不准？用 AI 结合路径与上下文推算并回查 TMDb
            </span>
          </div>
          <Button
            variant="tonal"
            disabled={aiMutation.isPending}
            onClick={() => {
              setAiError(null)
              aiMutation.mutate()
            }}
          >
            <SparklesIcon size={13} className={aiMutation.isPending ? 'animate-pulse' : undefined} />
            {aiMutation.isPending ? 'AI 分析研判中…' : 'AI 智能分析识别'}
          </Button>
        </div>

        {aiError && (
          <div
            className="flex flex-wrap items-center justify-between gap-2 rounded-xl px-3 py-2 text-xs"
            style={{
              backgroundColor: 'var(--mrd-danger-soft)',
              color: 'var(--mrd-danger)',
            }}
          >
            <span>{aiError}</span>
            <Link
              to="/settings"
              className="underline font-medium"
              onClick={onClose}
            >
              前往系统设置配置 AI →
            </Link>
          </div>
        )}

        {aiResult && (
          <div
            className="rounded-2xl border p-3 text-xs"
            style={{
              backgroundColor: aiResult.matched ? 'var(--mrd-success-soft)' : 'var(--mrd-accent-soft)',
              borderColor: aiResult.matched ? 'var(--mrd-success)' : 'var(--mrd-accent)',
            }}
          >
            <div className="flex flex-wrap items-center justify-between gap-2">
              <span className="font-semibold">
                {aiResult.matched ? 'AI 已锁定唯一 TMDb 作品并填入下方' : 'AI 已生成研判建议与候选'}
              </span>
              <span className="font-mono text-[11px] opacity-85">
                {aiResult.model} · 置信度 {Math.round(aiResult.confidence * 100)}%
              </span>
            </div>
            {(aiResult.title || aiResult.tmdb_id) && (
              <p className="mt-1 font-medium">
                {aiResult.title ?? '未命名'}
                {aiResult.release_year ? ` (${aiResult.release_year})` : ''}
                {aiResult.tmdb_id ? ` · TMDb #${aiResult.tmdb_id}` : ''}
                {aiResult.season !== null && aiResult.episode !== null
                  ? ` · S${String(aiResult.season).padStart(2, '0')}E${String(aiResult.episode).padStart(2, '0')}`
                  : ''}
              </p>
            )}
            <p className="mt-1 text-[11px] opacity-90">{aiResult.reason}</p>
          </div>
        )}

        {mergedCandidates.length > 0 && (
          <div className="space-y-2">
            <p className="text-xs font-medium" style={{ color: 'var(--mrd-text-secondary)' }}>
              {aiResult ? 'AI 复核与算法候选 · 点击可快速填入' : '算法候选 · 点击可快速填入'}
            </p>
            <div className="max-h-48 space-y-1.5 overflow-y-auto pr-1">
              {mergedCandidates.map(([cand, score]) => {
                const selected = tmdbIdInput.trim() === cand.media_external_id
                return (
                  <button
                    key={`${cand.media_kind}-${cand.media_external_id}`}
                    type="button"
                    onClick={() => {
                      setTmdbIdInput(cand.media_external_id)
                      setMediaKind(cand.media_kind === 'movie' ? 'movie' : 'tv')
                    }}
                    className="w-full cursor-pointer rounded-xl border p-2.5 text-left text-xs transition-colors"
                    style={{
                      backgroundColor: selected
                        ? 'var(--mrd-accent-soft)'
                        : 'var(--mrd-bg-subtle)',
                      borderColor: selected ? 'var(--mrd-accent)' : 'var(--mrd-border-subtle)',
                    }}
                  >
                    <div className="flex items-center justify-between gap-2">
                      <span className="font-semibold">
                        {cand.title}
                        {cand.release_year ? ` (${cand.release_year})` : ''}
                      </span>
                      <span className="font-mono text-[10px]" style={{ color: 'var(--mrd-accent)' }}>
                        TMDb #{cand.media_external_id} · {mediaKindLabel(cand.media_kind)} · 匹配度{' '}
                        {Math.round(score * 100)}%
                      </span>
                    </div>
                    {cand.overview && (
                      <p
                        className="mt-1 line-clamp-2 text-[11px]"
                        style={{ color: 'var(--mrd-text-tertiary)' }}
                      >
                        {cand.overview}
                      </p>
                    )}
                  </button>
                )
              })}
            </div>
          </div>
        )}

        <div className="grid gap-3 sm:grid-cols-2">
          <label className="space-y-1 text-xs">
            <span className="block font-medium">作品 ID</span>
            <input
              type="text"
              inputMode="numeric"
              value={tmdbIdInput}
              onChange={(e) => setTmdbIdInput(e.target.value)}
              placeholder="693134 / bgm-253 / tt…"
              className="mrd-input"
            />
          </label>

          <div className="space-y-1 text-xs">
            <span className="block font-medium">媒体类型</span>
            <GlassSelect
              ariaLabel="媒体类型"
              value={mediaKind}
              onChange={(v) => setMediaKind(v === 'movie' ? 'movie' : 'tv')}
              options={[
                { value: 'movie', label: '电影' },
                { value: 'tv', label: '剧集 / 动画' },
              ]}
            />
          </div>

        </div>

        {errorMsg && (
          <p className="text-xs" style={{ color: 'var(--mrd-danger)' }}>
            {errorMsg}
          </p>
        )}
      </div>
    </Dialog>
  )
}

function RulesAndParseBenchTab() {
  const queryClient = useQueryClient()
  const [fileName, setFileName] = useState(SAMPLE_FILENAMES[0].file_name)
  const [parentDir, setParentDir] = useState(SAMPLE_FILENAMES[0].parent_dir)
  const [grandparentDir, setGrandparentDir] = useState(SAMPLE_FILENAMES[0].grandparent_dir)
  const [previewResult, setPreviewResult] = useState<ParsePreviewResult | null>(null)
  const [previewError, setPreviewError] = useState<string | null>(null)

  const [ruleName, setRuleName] = useState('')
  const [ruleStage, setRuleStage] = useState<RuleStage>('replace')
  const [pattern, setPattern] = useState('')
  const [replacement, setReplacement] = useState('')
  const [episodeOffset, setEpisodeOffset] = useState('0')
  const [seasonScope, setSeasonScope] = useState('')
  const [usesLookaround, setUsesLookaround] = useState(false)
  const [priority, setPriority] = useState('100')
  const [ruleMessage, setRuleMessage] = useState<string | null>(null)

  const rulesQuery = useQuery({
    queryKey: ['recognition', 'rules'],
    queryFn: fetchRecognitionRules,
  })

  const previewMutation = useMutation({
    mutationFn: () =>
      previewMediaParse({
        file_name: fileName.trim(),
        parent_dir: parentDir.trim() || undefined,
        grandparent_dir: grandparentDir.trim() || undefined,
      }),
    onSuccess: (res) => {
      setPreviewError(null)
      setPreviewResult(res)
    },
    onError: (err) => {
      setPreviewError(
        err instanceof ApiClientError ? err.message : '分词预览失败，请检查输入。',
      )
    },
  })

  const createRuleMutation = useMutation({
    mutationFn: () =>
      createRecognitionRule({
        name: ruleName.trim(),
        rule_stage: ruleStage,
        pattern: pattern.trim(),
        replacement: ruleStage === 'replace' ? replacement : null,
        episode_offset:
          ruleStage === 'episode_offset' ? Number.parseInt(episodeOffset, 10) || 0 : null,
        season_scope:
          ruleStage === 'episode_offset' && seasonScope.trim()
            ? Number.parseInt(seasonScope.trim(), 10)
            : null,
        uses_lookaround: usesLookaround,
        priority: Number.parseInt(priority, 10) || 100,
        enabled: true,
      }),
    onSuccess: () => {
      setRuleName('')
      setPattern('')
      setReplacement('')
      setRuleMessage('已新增自定义识别规则，后续扫描与分词试跑会立即生效。')
      void queryClient.invalidateQueries({ queryKey: ['recognition', 'rules'] })
    },
    onError: (err) => {
      setRuleMessage(
        err instanceof ApiClientError ? err.message : '创建规则失败，请确认正则表达式语法。',
      )
    },
  })

  const toggleRuleMutation = useMutation({
    mutationFn: (rule: RecognitionRuleRecord) =>
      updateRecognitionRule(rule.id, { enabled: !rule.enabled }),
    onSuccess: () => {
      void queryClient.invalidateQueries({ queryKey: ['recognition', 'rules'] })
    },
  })

  const deleteRuleMutation = useMutation({
    mutationFn: (id: string) => deleteRecognitionRule(id),
    onSuccess: () => {
      void queryClient.invalidateQueries({ queryKey: ['recognition', 'rules'] })
    },
  })

  const rules = rulesQuery.data ?? []

  return (
    <div className="grid gap-5 lg:grid-cols-12">
      <section className="mrd-surface space-y-4 rounded-2xl p-5 lg:col-span-6">
        <div>
          <div className="flex items-center gap-2">
            <SparklesIcon size={16} />
            <h2 className="text-sm font-semibold">L0–L3 文件名识别试跑台</h2>
          </div>
          <p className="mt-1 text-xs" style={{ color: 'var(--mrd-text-tertiary)' }}>
            纯内存实时测试过滤闸门、自定义正则与词法引擎，不会对任何磁盘或 115 文件执行写入。
          </p>
        </div>

        <div className="flex flex-wrap gap-1.5">
          {SAMPLE_FILENAMES.map((sample) => (
            <Button
              size="sm"
              key={sample.label}
              onClick={() => {
                setFileName(sample.file_name)
                setParentDir(sample.parent_dir)
                setGrandparentDir(sample.grandparent_dir)
              }}
            >
              {sample.label}
            </Button>
          ))}
        </div>

        <div className="space-y-3 text-xs">
          <label className="block space-y-1">
            <span className="font-medium">媒体文件名</span>
            <input
              type="text"
              value={fileName}
              onChange={(e) => setFileName(e.target.value)}
              placeholder="必填，例如 Dune.Part.Two.2024.2160p.WEB-DL.DV.HEVC.mkv"
              className="mrd-input w-full font-mono text-xs"
            />
          </label>
          <div className="grid gap-3 sm:grid-cols-2">
            <label className="block space-y-1">
              <span className="font-medium">直接父目录</span>
              <input
                type="text"
                value={parentDir}
                onChange={(e) => setParentDir(e.target.value)}
                placeholder="选填，例如 Season 01"
                className="mrd-input w-full text-xs"
              />
            </label>
            <label className="block space-y-1">
              <span className="font-medium">上级目录</span>
              <input
                type="text"
                value={grandparentDir}
                onChange={(e) => setGrandparentDir(e.target.value)}
                placeholder="选填，例如 剧集名"
                className="mrd-input w-full text-xs"
              />
            </label>
          </div>
          <Button
            variant="primary"
            disabled={!fileName.trim() || previewMutation.isPending}
            onClick={() => previewMutation.mutate()}
          >
            <SparklesIcon size={13} />
            <span>{previewMutation.isPending ? '解析中…' : '立即试跑识别'}</span>
          </Button>
        </div>

        {previewError && (
          <p className="text-xs" style={{ color: 'var(--mrd-danger)' }}>
            {previewError}
          </p>
        )}

        {previewResult && (
          <div
            className="space-y-2.5 rounded-2xl border p-4 text-xs"
            style={{
              backgroundColor: 'var(--mrd-bg-subtle)',
              borderColor: 'var(--mrd-border-subtle)',
            }}
          >
            <div className="flex flex-wrap items-center justify-between gap-2">
              <span className="font-semibold">
                识别标题：{previewResult.parsed.title || '（空）'}
                {previewResult.parsed.year ? ` (${previewResult.parsed.year})` : ''}
              </span>
              <span
                className="rounded-full px-2.5 py-0.5 font-mono text-[10px] font-semibold"
                style={{
                  backgroundColor: 'var(--mrd-accent-soft)',
                  color: 'var(--mrd-accent)',
                }}
              >
                洗版分 {previewResult.washing_score} · {previewResult.parsed.kind_hint}
              </span>
            </div>

            <div className="grid gap-1.5 text-[11px] sm:grid-cols-2">
              <div>
                L0 闸门：
                {previewResult.l0_outcome.Accept
                  ? '放行'
                  : previewResult.l0_outcome.Filtered?.reason ??
                    previewResult.l0_outcome.SkippedUnsupported?.reason ??
                    '已过滤'}
              </div>
              <div>
                季集：
                {previewResult.parsed.season != null
                  ? `S${String(previewResult.parsed.season).padStart(2, '0')}`
                  : '无季号'}{' '}
                {previewResult.parsed.episodes.length > 0
                  ? `E${previewResult.parsed.episodes.join(', E')}`
                  : ''}
              </div>
              <div>分辨率：{previewResult.parsed.spec_tags.resolution ?? '—'}</div>
              <div>动态范围：{previewResult.parsed.spec_tags.dynamic_range ?? '—'}</div>
              <div>视频编码：{previewResult.parsed.spec_tags.video_codec ?? '—'}</div>
              <div>音频 / 制作组：{previewResult.parsed.spec_tags.audio_codec ?? '—'} / {previewResult.parsed.spec_tags.release_group ?? '—'}</div>
            </div>

            {previewResult.parsed.applied_rules.length > 0 && (
              <p className="text-[11px]" style={{ color: 'var(--mrd-text-secondary)' }}>
                命中自定义规则：{previewResult.parsed.applied_rules.join('、')}
              </p>
            )}

            {previewResult.sample_rendered_path && (
              <p
                className="break-all font-mono text-[11px]"
                style={{ color: 'var(--mrd-success)' }}
              >
                示例命名路径：{previewResult.sample_rendered_path}
              </p>
            )}
          </div>
        )}
      </section>

      <section className="mrd-surface space-y-4 rounded-2xl p-5 lg:col-span-6">
        <div>
          <h2 className="text-sm font-semibold">自定义词法规则</h2>
          <p className="mt-1 text-xs" style={{ color: 'var(--mrd-text-tertiary)' }}>
            按优先级依次执行：屏蔽排除 → 词法遮罩 → 标题替换 → 剧集集数偏移，支持环视正则引擎。
          </p>
        </div>

        <div
          className="space-y-3 rounded-2xl border p-3.5 text-xs"
          style={{
            backgroundColor: 'var(--mrd-bg-subtle)',
            borderColor: 'var(--mrd-border-subtle)',
          }}
        >
          <div className="grid gap-2.5 sm:grid-cols-2">
            <label className="block space-y-1">
              <span className="font-medium">规则名称</span>
              <input
                type="text"
                value={ruleName}
                onChange={(e) => setRuleName(e.target.value)}
                placeholder="例如：清理常见宣传后缀"
                className="mrd-input w-full text-xs"
              />
            </label>
            <div className="space-y-1">
              <span className="block font-medium">阶段类型</span>
              <GlassSelect
                ariaLabel="规则阶段"
                value={ruleStage}
                onChange={(v) => setRuleStage(v as RuleStage)}
                options={[
                  { value: 'replace', label: '标题替换' },
                  { value: 'shield', label: '词法遮罩' },
                  { value: 'exclude', label: '屏蔽过滤' },
                  { value: 'episode_offset', label: '集数偏移' },
                ]}
              />
            </div>
          </div>

          <label className="block space-y-1">
            <span className="font-medium">匹配正则</span>
            <input
              type="text"
              value={pattern}
              onChange={(e) => setPattern(e.target.value)}
              placeholder="例如：\[?XXX发布组\]?"
              className="mrd-input w-full font-mono text-xs"
            />
          </label>

          {ruleStage === 'replace' && (
            <label className="block space-y-1">
              <span className="font-medium">替换为</span>
              <input
                type="text"
                value={replacement}
                onChange={(e) => setReplacement(e.target.value)}
                placeholder="留空表示直接删除"
                className="mrd-input w-full font-mono text-xs"
              />
            </label>
          )}

          {ruleStage === 'episode_offset' && (
            <div className="grid gap-2.5 sm:grid-cols-2">
              <label className="block space-y-1">
                <span className="font-medium">集数偏移量</span>
                <input
                  type="number"
                  value={episodeOffset}
                  onChange={(e) => setEpisodeOffset(e.target.value)}
                  className="mrd-input w-full text-xs"
                />
              </label>
              <label className="block space-y-1">
                <span className="font-medium">限定季号</span>
                <input
                  type="number"
                  value={seasonScope}
                  onChange={(e) => setSeasonScope(e.target.value)}
                  placeholder="留空不限"
                  className="mrd-input w-full text-xs"
                />
              </label>
            </div>
          )}

          <div className="flex flex-wrap items-center justify-between gap-3">
            <div className="flex flex-wrap items-center gap-4">
              <label className="inline-flex cursor-pointer items-center gap-1.5">
                <input
                  type="checkbox"
                  checked={usesLookaround}
                  onChange={(e) => setUsesLookaround(e.target.checked)}
                />
                <span>启用环视 (fancy-regex)</span>
              </label>
              <label className="inline-flex items-center gap-1.5">
                <span>优先级</span>
                <input
                  type="number"
                  value={priority}
                  onChange={(e) => setPriority(e.target.value)}
                  className="mrd-input w-20 py-1 text-xs"
                />
              </label>
            </div>

            <Button
              variant="primary"
              disabled={!ruleName.trim() || !pattern.trim() || createRuleMutation.isPending}
              onClick={() => {
                setRuleMessage(null)
                createRuleMutation.mutate()
              }}
            >
              <PlusIcon size={13} />
              <span>{createRuleMutation.isPending ? '保存中…' : '新增规则'}</span>
            </Button>
          </div>

          {ruleMessage && (
            <p className="text-[11px]" style={{ color: 'var(--mrd-accent)' }}>
              {ruleMessage}
            </p>
          )}
        </div>

        {rules.length === 0 ? (
          <p className="py-4 text-center text-xs" style={{ color: 'var(--mrd-text-tertiary)' }}>
            尚未添加自定义规则，默认按官方 L3 词法引擎解析。
          </p>
        ) : (
          <div className="space-y-2">
            {rules.map((rule) => (
              <div
                key={rule.id}
                className="flex items-center justify-between gap-3 rounded-xl border p-3 text-xs"
                style={{
                  borderColor: 'var(--mrd-border-subtle)',
                  opacity: rule.enabled ? 1 : 0.6,
                }}
              >
                <div className="min-w-0 flex-1 space-y-0.5">
                  <div className="flex flex-wrap items-center gap-2">
                    <span className="font-semibold">{rule.name}</span>
                    <span
                      className="rounded-md px-1.5 py-0.5 text-[10px]"
                      style={{
                        backgroundColor: 'var(--mrd-accent-soft)',
                        color: 'var(--mrd-accent)',
                      }}
                    >
                      {ruleStageLabel(rule.rule_stage)}
                    </span>
                    <span className="font-mono text-[10px]" style={{ color: 'var(--mrd-text-tertiary)' }}>
                      P{rule.priority}
                      {rule.uses_lookaround ? ' · 环视' : ''}
                    </span>
                  </div>
                  <p
                    className="truncate font-mono text-[11px]"
                    style={{ color: 'var(--mrd-text-secondary)' }}
                  >
                    /{rule.pattern}/
                    {rule.replacement != null ? ` → "${rule.replacement}"` : ''}
                    {rule.episode_offset != null ? ` (offset ${rule.episode_offset})` : ''}
                  </p>
                </div>

                <div className="flex shrink-0 items-center gap-1.5">
                  <button
                    type="button"
                    onClick={() => toggleRuleMutation.mutate(rule)}
                    className="inline-flex cursor-pointer items-center gap-1 rounded-lg px-2.5 py-1 text-[11px] font-medium"
                    style={{
                      backgroundColor: rule.enabled
                        ? 'var(--mrd-success-soft)'
                        : 'var(--mrd-bg-subtle)',
                      color: rule.enabled
                        ? 'var(--mrd-success)'
                        : 'var(--mrd-text-secondary)',
                    }}
                  >
                    {rule.enabled && <CheckIcon size={11} />}
                    <span>{rule.enabled ? '已启用' : '已停用'}</span>
                  </button>
                  <Button
                    variant="ghost"
                    size="icon-sm"
                    className="opacity-70 hover:opacity-100"
                    onClick={() => deleteRuleMutation.mutate(rule.id)}
                    aria-label={`删除规则 ${rule.name}`}
                    style={{ color: 'var(--mrd-danger)' }}
                  >
                    <TrashIcon size={14} />
                  </Button>
                </div>
              </div>
            ))}
          </div>
        )}
      </section>
    </div>
  )
}
