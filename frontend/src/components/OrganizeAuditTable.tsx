import { Fragment, useState } from 'react'
import { Button } from './Button'
import { ChevronDownIcon, ChevronRightIcon, EditIcon } from './Icons'
import {
  formatBytes,
  type CandidateMatchItem,
  type MediaSpecTags,
  type OrganizeAuditSummary,
  type OrganizeItemOutcome,
  type OrganizeLogRecord,
  type LogBatchReport,
} from '../lib/api'
import { mediaKindLabel, tmdbUrl } from '../lib/format'

export interface OrganizeAuditRow {
  rowKey: string
  status: string
  actionTaken: string | null
  createdAt: string | null
  sourcePath: string
  targetPath: string | null
  message: string | null
  canReidentify: boolean
  canRollback: boolean
  sourceFileName: string
  sourceDir: string
  targetFileName: string | null
  targetDir: string | null
  fileSizeBytes: number | null
  mediaSource: string | null
  tmdbId: number | null
  imdbId: string | null
  matchRoute: string | null
  title: string | null
  originalTitle: string | null
  releaseYear: number | null
  mediaKind: string | null
  ratingTmdb: number | null
  libraryName: string | null
  classifySubdir: string | null
  seasonNumber: number | null
  episodeNumber: number | null
  episodeTitle: string | null
  seasonRule: string | null
  seasonEpisodeCount: number | null
  totalSeasons: number | null
  totalEpisodes: number | null
  seriesStatus: string | null
  washingScore: number | null
  specTags: Partial<MediaSpecTags> | null
  appliedRules: string[]
  generatedLocalPaths: string[]
  topCandidates: [CandidateMatchItem, number][]
  rawLog?: OrganizeLogRecord
}

function splitPathParts(path: string | null | undefined): { dir: string; file: string } {
  if (!path) return { dir: '—', file: '—' }
  const trimmed = path.trim()
  const idx = trimmed.lastIndexOf('/')
  if (idx <= 0) return { dir: idx === 0 ? '/' : '—', file: trimmed.replace(/^\//, '') || trimmed }
  return {
    dir: trimmed.slice(0, idx).trim() || '/',
    file: trimmed.slice(idx + 1) || trimmed,
  }
}

function buildRowFromAudit(
  base: {
    rowKey: string
    status: string
    actionTaken: string | null
    createdAt: string | null
    sourcePath: string
    targetPath: string | null
    message: string | null
    canReidentify: boolean
    canRollback: boolean
    topCandidates: [CandidateMatchItem, number][]
    rawLog?: OrganizeLogRecord
  },
  audit: OrganizeAuditSummary | null | undefined,
  fallback?: {
    fileName?: string
    title?: string | null
    releaseYear?: number | null
    mediaKind?: string | null
    tmdbId?: number | null
    washingScore?: number | null
    classifySubdir?: string | null
    season?: number | null
    episodes?: number[]
    specTags?: Partial<MediaSpecTags> | null
    appliedRules?: string[]
  },
): OrganizeAuditRow {
  const srcParts = splitPathParts(base.sourcePath)
  const dstParts = base.targetPath ? splitPathParts(base.targetPath) : null

  return {
    ...base,
    sourceFileName: audit?.source_file_name || fallback?.fileName || srcParts.file,
    sourceDir: audit?.source_dir || srcParts.dir,
    targetFileName: audit?.target_file_name ?? dstParts?.file ?? null,
    targetDir: audit?.target_dir ?? dstParts?.dir ?? null,
    fileSizeBytes: audit ? audit.file_size_bytes : null,
    mediaSource: audit?.media_source ?? (audit?.tmdb_id || fallback?.tmdbId ? 'tmdb' : null),
    tmdbId: audit?.tmdb_id ?? fallback?.tmdbId ?? null,
    imdbId: audit?.imdb_id ?? null,
    matchRoute: audit?.match_route ?? null,
    title: audit?.title ?? fallback?.title ?? null,
    originalTitle: audit?.original_title ?? null,
    releaseYear: audit?.release_year ?? fallback?.releaseYear ?? null,
    mediaKind: audit?.media_kind ?? fallback?.mediaKind ?? null,
    ratingTmdb: audit?.rating_tmdb ?? null,
    libraryName: audit?.library_name ?? null,
    classifySubdir: audit?.classify_subdir ?? fallback?.classifySubdir ?? null,
    seasonNumber: audit?.season_number ?? fallback?.season ?? null,
    episodeNumber: audit?.episode_number ?? fallback?.episodes?.[0] ?? null,
    episodeTitle: audit?.episode_title ?? null,
    seasonRule: audit?.season_rule ?? null,
    seasonEpisodeCount: audit?.season_episode_count ?? null,
    totalSeasons: audit?.total_seasons ?? null,
    totalEpisodes: audit?.total_episodes ?? null,
    seriesStatus: audit?.series_status ?? null,
    washingScore: audit?.washing_score ?? fallback?.washingScore ?? null,
    specTags: audit?.spec_tags ?? fallback?.specTags ?? null,
    appliedRules: audit?.applied_rules ?? fallback?.appliedRules ?? [],
    generatedLocalPaths: audit?.generated_local_paths ?? [],
  }
}

export function outcomeToAuditRow(item: OrganizeItemOutcome, idx: number): OrganizeAuditRow {
  return buildRowFromAudit(
    {
      rowKey: `${item.log_id ?? item.source_path}-${idx}`,
      status: item.status,
      actionTaken: item.audit?.action_taken ?? (item.status === 'dry_run' ? 'dry_run' : null),
      createdAt: null,
      sourcePath: item.source_path,
      targetPath: item.target_path,
      message: item.message,
      canReidentify: false,
      canRollback: false,
      topCandidates: [],
    },
    item.audit,
    {
      fileName: item.file_name,
      title: item.title,
      mediaKind: item.media_kind,
      tmdbId: item.tmdb_id,
      washingScore: item.washing_score,
    },
  )
}

export function logToAuditRow(log: OrganizeLogRecord): OrganizeAuditRow {
  const parsed = log.parse_snapshot?.parsed
  // Duplicate / skipped rows point at another entry's file and own nothing to undo.
  const canRollback =
    !['reverted', 'duplicate', 'skipped_inferior', 'deduplicated'].includes(log.status) &&
    Boolean(log.media_file_id || log.target_path)

  return buildRowFromAudit(
    {
      rowKey: log.id,
      status: log.status,
      actionTaken: log.action_taken,
      createdAt: log.created_at,
      sourcePath: log.source_path,
      targetPath: log.target_path,
      message: log.error_message,
      canReidentify: log.status !== 'deduplicated',
      canRollback,
      topCandidates: log.parse_snapshot?.top_candidates ?? [],
      rawLog: log,
    },
    log.parse_snapshot?.audit,
    {
      title: parsed?.title || null,
      releaseYear: parsed?.year ?? null,
      tmdbId: log.parse_snapshot?.matched_tmdb_id ?? null,
      classifySubdir: log.parse_snapshot?.classify_subdir ?? null,
      season: parsed?.season ?? null,
      episodes: parsed?.episodes,
      specTags: parsed?.spec_tags ?? null,
      appliedRules: parsed?.applied_rules ?? [],
    },
  )
}

/** One line on what a batch re-identification or rollback did. */
export function describeLogBatch(report: LogBatchReport): string {
  return [
    ...Object.entries(report.statuses).map(([status, n]) => `${statusMeta(status).label} ${n}`),
    report.failures.length ? `失败 ${report.failures.length}` : null,
  ]
    .filter(Boolean)
    .join(' · ')
}

export function statusMeta(status: string): { label: string; bg: string; color: string } {
  switch (status) {
    case 'indexed':
      return { label: '已入库', bg: 'var(--mrd-success-soft)', color: 'var(--mrd-success)' }
    case 'dry_run':
      return { label: '模拟预览', bg: 'var(--mrd-accent-soft)', color: 'var(--mrd-accent)' }
    case 'needs_manual_fix':
      return { label: '待人工匹配', bg: 'var(--mrd-danger-soft)', color: 'var(--mrd-danger)' }
    case 'duplicate':
      return { label: '重复保留', bg: 'var(--mrd-bg-subtle)', color: 'var(--mrd-text-secondary)' }
    case 'skipped_inferior':
      return { label: '已有更优版', bg: 'var(--mrd-bg-subtle)', color: 'var(--mrd-text-secondary)' }
    case 'skipped_status_changed':
      return { label: '状态已变更跳过', bg: 'var(--mrd-bg-subtle)', color: 'var(--mrd-text-tertiary)' }
    case 'skipped_unsupported':
    case 'filtered':
      return { label: '过滤跳过', bg: 'var(--mrd-bg-subtle)', color: 'var(--mrd-text-tertiary)' }
    case 'reverted':
      return { label: '已撤回', bg: 'var(--mrd-bg-subtle)', color: 'var(--mrd-text-tertiary)' }
    case 'deduplicated':
      return { label: '已清理副本', bg: 'var(--mrd-bg-subtle)', color: 'var(--mrd-text-tertiary)' }
    case 'failed_retry':
      return { label: '待重试', bg: 'var(--mrd-danger-soft)', color: 'var(--mrd-danger)' }
    default:
      return { label: status, bg: 'var(--mrd-accent-soft)', color: 'var(--mrd-accent)' }
  }
}

function actionLabel(action: string | null): string | null {
  if (!action) return null
  switch (action) {
    case 'dry_run':
      return '只读模拟 · 未改网盘与数据库'
    case 'index_only':
      return '文件未移动'
    case 'move_and_rename':
      return '115 移动并重命名'
    case 'moved_to_unrecognized':
      return '移入未识别隔离目录'
    case 'hardlink':
      return '本地硬链接整理'
    case 'copy':
      return '本地拷贝整理'
    case 'needs_manual_fix':
      return '挂起待人工确认'
    case 'duplicate':
      return 'SHA-1 重复跳过'
    case 'skipped_inferior':
      return '画质不及现版跳过'
    default:
      return action
  }
}

function formatSeriesSummary(row: OrganizeAuditRow): string | null {
  const parts: string[] = []
  if (row.seasonEpisodeCount != null) parts.push(`本季 ${row.seasonEpisodeCount} 集`)
  if (row.totalSeasons != null || row.totalEpisodes != null) {
    if (row.totalSeasons != null && row.totalEpisodes != null) {
      parts.push(`全剧 ${row.totalSeasons} 季共 ${row.totalEpisodes} 集`)
    } else if (row.totalEpisodes != null) {
      parts.push(`共 ${row.totalEpisodes} 集`)
    }
  }
  if (row.seriesStatus) parts.push(row.seriesStatus)
  return parts.length > 0 ? parts.join(' · ') : null
}

export function OrganizeAuditTable({
  rows,
  emptyMessage = '暂无符合条件的整理记录。',
  onReidentify,
  onRollback,
  rollbackPending = false,
  selectedIds,
  onToggleSelect,
  onToggleAll,
}: {
  rows: OrganizeAuditRow[]
  emptyMessage?: string
  onReidentify?: (log: OrganizeLogRecord) => void
  onRollback?: (logId: string) => void
  rollbackPending?: boolean
  selectedIds?: ReadonlySet<string>
  onToggleSelect?: (logId: string) => void
  onToggleAll?: (logIds: string[]) => void
}) {
  const [expandedKeys, setExpandedKeys] = useState<Record<string, boolean>>({})
  const [confirmRollbackId, setConfirmRollbackId] = useState<string | null>(null)

  const showActionsCol = Boolean(onReidentify || onRollback)
  const selectable = Boolean(onToggleSelect && selectedIds)
  const selectableIds = rows.flatMap((r) => (r.rawLog ? [r.rawLog.id] : []))
  const allSelected =
    selectable && selectableIds.length > 0 && selectableIds.every((id) => selectedIds!.has(id))

  if (rows.length === 0) {
    return (
      <div
        className="mt-4 rounded-2xl border border-dashed px-4 py-10 text-center text-xs"
        style={{
          borderColor: 'var(--mrd-border-subtle)',
          color: 'var(--mrd-text-tertiary)',
        }}
      >
        {emptyMessage}
      </div>
    )
  }

  return (
    <div
      className="mt-4 overflow-x-auto rounded-2xl border"
      style={{
        borderColor: 'var(--mrd-border-subtle)',
        backgroundColor: 'var(--mrd-bg-surface)',
      }}
    >
      <table className="w-full min-w-[1040px] border-collapse text-left text-xs">
        <thead>
          <tr
            className="border-b text-[11px] font-semibold"
            style={{
              borderColor: 'var(--mrd-border-subtle)',
              backgroundColor: 'var(--mrd-bg-subtle)',
              color: 'var(--mrd-text-secondary)',
            }}
          >
            {selectable && (
              <th className="w-9 py-2.5 pl-3.5">
                <input
                  type="checkbox"
                  aria-label="全选"
                  checked={allSelected}
                  onChange={() => onToggleAll?.(selectableIds)}
                  className="h-4 w-4 cursor-pointer accent-[var(--mrd-accent)]"
                />
              </th>
            )}
            <th className="w-[138px] px-3.5 py-2.5">状态 / 动作</th>
            <th className="min-w-[235px] px-3.5 py-2.5">重命名前 → 后</th>
            <th className="min-w-[225px] px-3.5 py-2.5">整理路径变化</th>
            <th className="min-w-[185px] px-3.5 py-2.5">刮削来源 & TMDb</th>
            <th className="min-w-[215px] px-3.5 py-2.5">分季规则 & 总集数</th>
            <th className="w-[140px] px-3.5 py-2.5 text-right">操作 / 明细</th>
          </tr>
        </thead>
        <tbody className="divide-y" style={{ borderColor: 'var(--mrd-border-subtle)' }}>
          {rows.map((row) => {
            const badge = statusMeta(row.status)
            const actText = actionLabel(row.actionTaken)
            const expanded = Boolean(expandedKeys[row.rowKey])
            const seriesSummary = formatSeriesSummary(row)
            const isSeries =
              row.mediaKind !== 'movie' &&
              (row.seasonNumber != null ||
                row.episodeNumber != null ||
                seriesSummary != null ||
                Boolean(
                  row.seasonRule &&
                    row.seasonRule !== '电影（无需分季）' &&
                    row.seasonRule !== '电影',
                ))

            const specChips = [
              row.specTags?.resolution,
              row.specTags?.source,
              row.specTags?.dynamic_range,
              row.specTags?.video_codec,
              row.specTags?.audio_codec,
              row.specTags?.subtitle_tag,
            ].filter((v): v is string => Boolean(v))

            return (
              <Fragment key={row.rowKey}>
                <tr className="align-top transition-colors hover:bg-black/[0.02] dark:hover:bg-white/[0.02]">
                  {selectable && (
                    <td className="py-3 pl-3.5">
                      {row.rawLog && (
                        <input
                          type="checkbox"
                          aria-label={`选择 ${row.sourceFileName}`}
                          checked={selectedIds!.has(row.rawLog.id)}
                          onChange={() => onToggleSelect?.(row.rawLog!.id)}
                          className="h-4 w-4 cursor-pointer accent-[var(--mrd-accent)]"
                        />
                      )}
                    </td>
                  )}
                  {/* Col 1: Status & Action */}
                  <td className="px-3.5 py-3">
                    <div className="space-y-1.5">
                      <span
                        className="inline-block whitespace-nowrap rounded-full px-2 py-0.5 text-[10px] font-semibold"
                        style={{ backgroundColor: badge.bg, color: badge.color }}
                      >
                        {badge.label}
                      </span>
                      {actText && (
                        <p className="text-[11px] font-medium leading-snug" style={{ color: 'var(--mrd-text-secondary)' }}>
                          {actText}
                        </p>
                      )}
                      {row.createdAt && (
                        <p className="font-mono text-[10px]" style={{ color: 'var(--mrd-text-tertiary)' }}>
                          {new Date(row.createdAt).toLocaleString()}
                        </p>
                      )}
                    </div>
                  </td>

                  {/* Col 2: Filename Before -> After */}
                  <td className="px-3.5 py-3">
                    <div className="space-y-1.5">
                      <div className="flex items-start gap-1.5">
                        <span
                          className="mt-0.5 shrink-0 rounded px-1 py-0.2 text-[10px] font-medium"
                          style={{ backgroundColor: 'var(--mrd-bg-subtle)', color: 'var(--mrd-text-tertiary)' }}
                        >
                          前
                        </span>
                        <div className="min-w-0 flex-1">
                          <p className="break-all font-mono text-[11px] leading-snug" style={{ color: 'var(--mrd-text-secondary)' }}>
                            {row.sourceFileName}
                          </p>
                          {row.fileSizeBytes != null && row.fileSizeBytes > 0 && (
                            <span className="text-[10px]" style={{ color: 'var(--mrd-text-tertiary)' }}>
                              {formatBytes(row.fileSizeBytes)}
                            </span>
                          )}
                        </div>
                      </div>

                      <div className="flex items-start gap-1.5">
                        <span
                          className="mt-0.5 shrink-0 rounded px-1 py-0.2 text-[10px] font-medium"
                          style={{
                            backgroundColor: row.targetFileName ? 'var(--mrd-success-soft)' : 'var(--mrd-bg-subtle)',
                            color: row.targetFileName ? 'var(--mrd-success)' : 'var(--mrd-text-tertiary)',
                          }}
                        >
                          后
                        </span>
                        <p
                          className="min-w-0 flex-1 break-all font-mono text-[11px] font-medium leading-snug"
                          style={{
                            color: row.targetFileName ? 'var(--mrd-text-primary)' : 'var(--mrd-text-tertiary)',
                          }}
                        >
                          {row.targetFileName ?? '保持不变 / 未输出目标文件名'}
                        </p>
                      </div>

                      {(specChips.length > 0 || row.washingScore != null) && (
                        <div className="flex flex-wrap gap-1 pt-0.5">
                          {specChips.map((chip) => (
                            <span
                              key={chip}
                              className="rounded px-1.5 py-0.5 font-mono text-[10px]"
                              style={{ backgroundColor: 'var(--mrd-bg-subtle)', color: 'var(--mrd-text-secondary)' }}
                            >
                              {chip}
                            </span>
                          ))}
                          {row.washingScore != null && (
                            <span
                              className="rounded px-1.5 py-0.5 font-mono text-[10px] font-semibold"
                              style={{ backgroundColor: 'var(--mrd-accent-soft)', color: 'var(--mrd-accent)' }}
                            >
                              洗版 {row.washingScore}
                            </span>
                          )}
                        </div>
                      )}
                    </div>
                  </td>

                  {/* Col 3: Storage Paths Before -> After */}
                  <td className="px-3.5 py-3">
                    <div className="space-y-1.5">
                      <div className="flex items-start gap-1.5">
                        <span
                          className="mt-0.5 shrink-0 rounded px-1 py-0.2 text-[10px] font-medium"
                          style={{ backgroundColor: 'var(--mrd-bg-subtle)', color: 'var(--mrd-text-tertiary)' }}
                        >
                          源
                        </span>
                        <p
                          className="min-w-0 flex-1 break-all font-mono text-[11px] leading-snug"
                          style={{ color: 'var(--mrd-text-secondary)' }}
                        >
                          {row.sourceDir}
                        </p>
                      </div>

                      <div className="flex items-start gap-1.5">
                        <span
                          className="mt-0.5 shrink-0 rounded px-1 py-0.2 text-[10px] font-medium"
                          style={{
                            backgroundColor: row.targetDir ? 'var(--mrd-accent-soft)' : 'var(--mrd-bg-subtle)',
                            color: row.targetDir ? 'var(--mrd-accent)' : 'var(--mrd-text-tertiary)',
                          }}
                        >
                          目
                        </span>
                        <p
                          className="min-w-0 flex-1 break-all font-mono text-[11px] leading-snug"
                          style={{ color: row.targetDir ? 'var(--mrd-text-primary)' : 'var(--mrd-text-tertiary)' }}
                        >
                          {row.targetDir ?? '无目标目录变更'}
                        </p>
                      </div>

                      {(row.libraryName || row.classifySubdir) && (
                        <div className="flex flex-wrap gap-1 pt-0.5 text-[10px]">
                          {row.libraryName && (
                            <span
                              className="rounded px-1.5 py-0.5 font-medium"
                              style={{ backgroundColor: 'var(--mrd-bg-subtle)', color: 'var(--mrd-text-primary)' }}
                            >
                              库：{row.libraryName}
                            </span>
                          )}
                          {row.classifySubdir && (
                            <span
                              className="rounded px-1.5 py-0.5"
                              style={{ backgroundColor: 'var(--mrd-accent-soft)', color: 'var(--mrd-accent)' }}
                            >
                              分类：{row.classifySubdir}
                            </span>
                          )}
                        </div>
                      )}
                    </div>
                  </td>

                  {/* Col 4: Scraper Source & TMDb ID */}
                  <td className="px-3.5 py-3">
                    <div className="space-y-1">
                      <p className="font-semibold leading-snug">
                        {row.title ?? '暂未匹配作品'}
                        {row.releaseYear ? ` (${row.releaseYear})` : ''}
                      </p>
                      {row.originalTitle && row.originalTitle !== row.title && (
                        <p className="line-clamp-1 text-[10px]" style={{ color: 'var(--mrd-text-tertiary)' }}>
                          原名：{row.originalTitle}
                        </p>
                      )}
                      <div className="flex flex-wrap items-center gap-1 pt-0.5">
                        {row.tmdbId != null ? (
                          <a
                            href={tmdbUrl(row.mediaKind, row.tmdbId)}
                            target="_blank"
                            rel="noreferrer"
                            className="inline-flex items-center rounded-md px-1.5 py-0.5 font-mono text-[10px] font-semibold hover:underline"
                            style={{ backgroundColor: 'var(--mrd-accent-soft)', color: 'var(--mrd-accent)' }}
                          >
                            TMDb #{row.tmdbId}
                          </a>
                        ) : (
                          <span
                            className="rounded-md px-1.5 py-0.5 text-[10px]"
                            style={{ backgroundColor: 'var(--mrd-bg-subtle)', color: 'var(--mrd-text-tertiary)' }}
                          >
                            未绑定 TMDb
                          </span>
                        )}
                        {row.mediaKind && (
                          <span
                            className="rounded-md px-1.5 py-0.5 text-[10px]"
                            style={{ backgroundColor: 'var(--mrd-bg-subtle)', color: 'var(--mrd-text-secondary)' }}
                          >
                            {mediaKindLabel(row.mediaKind)}
                          </span>
                        )}
                        {row.ratingTmdb != null && (
                          <span className="font-mono text-[10px] font-semibold text-amber-500">
                            ★ {row.ratingTmdb.toFixed(1)}
                          </span>
                        )}
                      </div>
                      {row.imdbId && (
                        <p className="font-mono text-[10px]" style={{ color: 'var(--mrd-text-tertiary)' }}>
                          IMDb: {row.imdbId}
                        </p>
                      )}
                      {row.matchRoute && (
                        <p className="text-[10px]" style={{ color: 'var(--mrd-text-tertiary)' }}>
                          途径：{row.matchRoute}
                        </p>
                      )}
                    </div>
                  </td>

                  {/* Col 5: Season Rule & Total Episodes */}
                  <td className="px-3.5 py-3">
                    {isSeries ? (
                      <div className="space-y-1">
                        <div className="flex flex-wrap items-center gap-1.5">
                          {row.seasonNumber != null && (
                            <span
                              className="rounded-md px-1.5 py-0.5 font-mono text-[10px] font-semibold"
                              style={{ backgroundColor: 'var(--mrd-accent-soft)', color: 'var(--mrd-accent)' }}
                            >
                              S{String(row.seasonNumber).padStart(2, '0')}
                              {row.episodeNumber != null
                                ? `E${String(row.episodeNumber).padStart(2, '0')}`
                                : ''}
                            </span>
                          )}
                          {row.episodeTitle && (
                            <span className="line-clamp-1 text-[11px] font-medium">
                              {row.episodeTitle}
                            </span>
                          )}
                        </div>
                        {seriesSummary && (
                          <p className="text-[11px] font-semibold" style={{ color: 'var(--mrd-text-primary)' }}>
                            {seriesSummary}
                          </p>
                        )}
                        {row.seasonRule && (
                          <p className="text-[11px] leading-relaxed" style={{ color: 'var(--mrd-text-secondary)' }}>
                            {row.seasonRule}
                          </p>
                        )}
                      </div>
                    ) : row.mediaKind === 'movie' ? (
                      <div className="space-y-1">
                        <p className="text-[11px] font-medium" style={{ color: 'var(--mrd-text-secondary)' }}>
                          {row.seasonRule === '电影（无需分季）' ? '电影' : (row.seasonRule ?? '电影')}
                        </p>
                        {row.message && (
                          <p className="line-clamp-2 text-[10px]" style={{ color: 'var(--mrd-text-tertiary)' }}>
                            {row.message}
                          </p>
                        )}
                      </div>
                    ) : (
                      <p
                        className="text-[11px] leading-relaxed"
                        style={{
                          color: row.status === 'needs_manual_fix' ? 'var(--mrd-danger)' : 'var(--mrd-text-tertiary)',
                        }}
                      >
                        {row.message ?? row.seasonRule ?? '—'}
                      </p>
                    )}
                  </td>

                  {/* Col 6: Row Actions */}
                  <td className="px-3.5 py-3 text-right">
                    <div className="flex flex-col items-end gap-1.5 whitespace-nowrap">
                      <Button
                        size="sm"
                        onClick={() =>
                          setExpandedKeys((prev) => ({ ...prev, [row.rowKey]: !prev[row.rowKey] }))
                        }
                      >
                        {expanded ? <ChevronDownIcon size={12} /> : <ChevronRightIcon size={12} />}
                        <span>{expanded ? '收起明细' : '完整明细'}</span>
                      </Button>

                      {showActionsCol && row.rawLog && onReidentify && row.canReidentify && (
                        <Button
                          size="sm"
                          onClick={() => onReidentify(row.rawLog!)}
                          style={{ backgroundColor: 'var(--mrd-bg-surface)' }}
                        >
                          <EditIcon size={11} />
                          <span>人工纠偏</span>
                        </Button>
                      )}

                      {showActionsCol && row.rawLog && onRollback && row.canRollback && (
                        confirmRollbackId === row.rawLog.id ? (
                          <div className="flex items-center gap-1">
                            <Button
                              variant="danger"
                              size="sm"
                              disabled={rollbackPending}
                              onClick={() => {
                                onRollback(row.rawLog!.id)
                                setConfirmRollbackId(null)
                              }}
                            >
                              {rollbackPending ? '撤回中…' : '确认撤回'}
                            </Button>
                            <Button size="sm" onClick={() => setConfirmRollbackId(null)}>
                              取消
                            </Button>
                          </div>
                        ) : (
                          <button
                            type="button"
                            onClick={() => setConfirmRollbackId(row.rawLog!.id)}
                            className="cursor-pointer rounded-lg px-2 py-1 text-[11px] font-medium hover:underline"
                            style={{ color: 'var(--mrd-danger)' }}
                          >
                            撤回
                          </button>
                        )
                      )}
                    </div>
                  </td>
                </tr>

                {expanded && (
                  <tr>
                    <td
                      colSpan={selectable ? 7 : 6}
                      className="px-4 py-3 text-[11px]"
                      style={{ backgroundColor: 'var(--mrd-bg-subtle)' }}
                    >
                      <div className="grid gap-2 md:grid-cols-2">
                        <div>
                          <span className="font-semibold" style={{ color: 'var(--mrd-text-secondary)' }}>
                            完整源路径：
                          </span>
                          <span className="break-all font-mono">{row.sourcePath}</span>
                        </div>
                        <div>
                          <span className="font-semibold" style={{ color: 'var(--mrd-text-secondary)' }}>
                            完整目标路径：
                          </span>
                          <span className="break-all font-mono">{row.targetPath ?? '无'}</span>
                        </div>
                        {row.appliedRules.length > 0 && (
                          <div>
                            <span className="font-semibold" style={{ color: 'var(--mrd-text-secondary)' }}>
                              命中自定义规则：
                            </span>
                            <span>{row.appliedRules.join('、')}</span>
                          </div>
                        )}
                        {row.generatedLocalPaths.length > 0 && (
                          <div>
                            <span className="font-semibold" style={{ color: 'var(--mrd-text-secondary)' }}>
                              生成/外投本地文件：
                            </span>
                            <span className="break-all font-mono">
                              {row.generatedLocalPaths.join(' | ')}
                            </span>
                          </div>
                        )}
                        {row.message && (
                          <div className="md:col-span-2">
                            <span className="font-semibold" style={{ color: 'var(--mrd-text-secondary)' }}>
                              执行说明 / 原因：
                            </span>
                            <span>{row.message}</span>
                          </div>
                        )}
                        {row.topCandidates.length > 0 && (
                          <div className="md:col-span-2">
                            <span className="font-semibold" style={{ color: 'var(--mrd-text-secondary)' }}>
                              算法候选列表：
                            </span>
                            <span>
                              {row.topCandidates
                                .map(
                                  ([cand, score]) =>
                                    `${cand.title}${cand.release_year ? ` (${cand.release_year})` : ''} [TMDb #${cand.media_external_id}, ${Math.round(score * 100)}%]`,
                                )
                                .join('；')}
                            </span>
                          </div>
                        )}
                      </div>
                    </td>
                  </tr>
                )}
              </Fragment>
            )
          })}
        </tbody>
      </table>
    </div>
  )
}
