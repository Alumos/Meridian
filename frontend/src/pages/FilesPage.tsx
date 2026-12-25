import { useEffect, useMemo, useRef, useState } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { useNavigate } from '@tanstack/react-router'
import { AnimatePresence } from 'motion/react'
import { Button, LinkButton } from '../components/Button'
import { Segmented } from '../components/Segmented'
import { notify } from '../components/Toaster'
import { ConfirmDialog, Dialog } from '../components/Dialog'
import { AppShell } from '../components/AppShell'
import { GlassSelect, type GlassSelectOption } from '../components/GlassSelect'
import {
  ArrowUpIcon,
  ClipboardIcon,
  CloudIcon,
  CopyIcon,
  EditIcon,
  FileIcon,
  FilmIcon,
  FolderIcon,
  FolderPlusIcon,
  HardDriveIcon,
  LinkIcon,
  RefreshIcon,
  ScissorsIcon,
  SearchIcon,
  TrashIcon,
} from '../components/Icons'
import { FsBreadcrumbs } from '../components/FsBreadcrumbs'
import { PathPickerModal } from '../components/PathPickerModal'
import { RecycleBinModal } from '../components/RecycleBinModal'
import { ShareReceiveModal } from '../components/ShareReceiveModal'
import { errorText } from '../lib/format'
import {
  ApiClientError,
  copyFs,
  isPluginDrive,
  deleteFs,
  fetchFsSources,
  formatBytes,
  listFs,
  mkdirFs,
  moveFs,
  renameFs,
  uploadLocalTo115,
  type FsEntry,
  type FsSourceType,
  type SessionUserInfo,
} from '../lib/api'

interface ClipboardState {
  mode: 'copy' | 'cut'
  sourceType: FsSourceType
  accountId?: string
  paths: string[]
  names: string[]
}

const VIDEO_EXTS = new Set(['mp4', 'mkv', 'avi', 'mov', 'wmv', 'ts', 'm2ts', 'flv', 'webm', 'iso'])
const PAGE_SIZE_OPTIONS: GlassSelectOption[] = [
  { value: '20', label: '每页 20 项' },
  { value: '50', label: '每页 50 项' },
  { value: '100', label: '每页 100 项' },
]

function formatMtime(epoch: number | null): string {
  if (!epoch || epoch <= 0) return '—'
  const dt = new Date(epoch * 1000)
  const y = dt.getFullYear()
  const m = String(dt.getMonth() + 1).padStart(2, '0')
  const d = String(dt.getDate()).padStart(2, '0')
  const hh = String(dt.getHours()).padStart(2, '0')
  const mm = String(dt.getMinutes()).padStart(2, '0')
  return `${y}-${m}-${d} ${hh}:${mm}`
}

export function FilesPage({
  user,
  initialSource,
  initialAccountId,
}: {
  user: SessionUserInfo
  initialSource?: FsSourceType
  initialAccountId?: string
}) {
  const queryClient = useQueryClient()
  const navigate = useNavigate()
  const selectAllRef = useRef<HTMLInputElement>(null)

  const [sourceType, setSourceType] = useState<FsSourceType>(initialSource ?? 'p115')
  const [accountId, setAccountId] = useState<string>(initialAccountId ?? '')
  const [currentPath, setCurrentPath] = useState<string>(initialSource === 'local' ? '' : '0')
  const [page, setPage] = useState(1)
  const [pageSize, setPageSize] = useState(50)
  const [searchInput, setSearchInput] = useState('')
  const [activeQuery, setActiveQuery] = useState('')

  const [selectedIds, setSelectedIds] = useState<Set<string>>(() => new Set())
  const [clipboard, setClipboard] = useState<ClipboardState | null>(null)

  const [showMkdirModal, setShowMkdirModal] = useState(false)
  const [mkdirName, setMkdirName] = useState('')
  const [renameTarget, setRenameTarget] = useState<FsEntry | null>(null)
  const [renameName, setRenameName] = useState('')
  const [deleteTargets, setDeleteTargets] = useState<FsEntry[]>([])
  const [transferModalMode, setTransferModalMode] = useState<'move' | 'copy' | null>(null)
  const [showShareModal, setShowShareModal] = useState(false)
  const [showRecycleBin, setShowRecycleBin] = useState(false)
  const [uploadAccountId, setUploadAccountId] = useState('')
  const [showUploadPicker, setShowUploadPicker] = useState(false)

  const sourcesQuery = useQuery({
    queryKey: ['fs', 'sources'],
    queryFn: fetchFsSources,
  })

  const accounts = sourcesQuery.data?.p115_accounts ?? []
  const localRoots = sourcesQuery.data?.local_roots ?? []

  useEffect(() => {
    if (initialSource) {
      setSourceType(initialSource)
      setCurrentPath(initialSource === 'p115' ? '0' : '')
      setPage(1)
      setSelectedIds(new Set())
    }
    if (initialAccountId) {
      setAccountId(initialAccountId)
    }
  }, [initialSource, initialAccountId])

  useEffect(() => {
    if (sourceType === 'p115' && !accountId && accounts.length > 0) {
      const enabledAcct = accounts.find((a) => a.enabled) ?? accounts[0]
      if (enabledAcct) {
        setAccountId(enabledAcct.id)
      }
    }
  }, [sourceType, accountId, accounts])

  useEffect(() => {
    if (sourceType === 'local' && !currentPath && localRoots.length > 0) {
      const ready = localRoots.find((r) => r.exists) ?? localRoots[0]
      if (ready?.exists) {
        setCurrentPath(ready.path)
      }
    }
  }, [sourceType, currentPath, localRoots])

  const canQueryList =
    sourceType === 'local'
      ? localRoots.some((r) => r.exists)
      : Boolean(accountId)

  const listQuery = useQuery({
    queryKey: ['fs', 'list', sourceType, accountId, currentPath, page, pageSize, activeQuery],
    queryFn: () =>
      listFs({
        source_type: sourceType,
        account_id: sourceType === 'p115' ? accountId : undefined,
        path: currentPath || undefined,
        page,
        page_size: pageSize,
        query: activeQuery || undefined,
      }),
    enabled: canQueryList,
  })

  const items = listQuery.data?.items ?? []
  const resolvedPath = listQuery.data?.current_path ?? currentPath
  const totalItems = listQuery.data?.total ?? 0
  const totalPages = Math.max(1, Math.ceil(totalItems / pageSize))

  const allOnPageSelected = items.length > 0 && items.every((item) => selectedIds.has(item.id))
  const someOnPageSelected = items.some((item) => selectedIds.has(item.id)) && !allOnPageSelected

  useEffect(() => {
    if (selectAllRef.current) {
      selectAllRef.current.indeterminate = someOnPageSelected
    }
  }, [someOnPageSelected])

  const selectedEntries = useMemo(
    () => items.filter((item) => selectedIds.has(item.id)),
    [items, selectedIds],
  )

  async function refreshCurrentDir() {
    setSelectedIds(new Set())
    await queryClient.invalidateQueries({ queryKey: ['fs', 'list'] })
  }

  function showOk(text: string) {
    notify({ kind: 'ok', text })
  }

  function showErr(err: unknown, fallback: string) {
    notify({ kind: 'err', text: errorText(err, fallback) })
  }

  const mkdirMutation = useMutation({
    mutationFn: mkdirFs,
    onSuccess: async (created) => {
      setShowMkdirModal(false)
      setMkdirName('')
      showOk(`已新建文件夹「${created.name}」`)
      await refreshCurrentDir()
    },
    onError: (err) => showErr(err, '新建文件夹失败'),
  })

  const renameMutation = useMutation({
    mutationFn: renameFs,
    onSuccess: async () => {
      setRenameTarget(null)
      setRenameName('')
      showOk('重命名成功')
      await refreshCurrentDir()
    },
    onError: (err) => showErr(err, '重命名失败'),
  })

  const moveMutation = useMutation({
    mutationFn: moveFs,
    onSuccess: async (res, vars) => {
      setTransferModalMode(null)
      if (clipboard?.mode === 'cut' && vars.paths.every((p) => clipboard.paths.includes(p))) {
        setClipboard(null)
      }
      showOk(`已成功移动 ${res.affected} 个项目`)
      await refreshCurrentDir()
    },
    onError: (err) => showErr(err, '移动项目失败'),
  })

  const copyMutation = useMutation({
    mutationFn: copyFs,
    onSuccess: async (res) => {
      setTransferModalMode(null)
      showOk(`已成功复制 ${res.affected} 个项目`)
      await refreshCurrentDir()
    },
    onError: (err) => showErr(err, '复制项目失败'),
  })

  // Plugin drives have no recycle bin here and cannot copy.
  const onDrive = sourceType === 'p115' && isPluginDrive(accounts.find((a) => a.id === accountId))

  const openApiAccounts = useMemo(
    () => accounts.filter((a) => a.driver_type === 'p115' && a.enabled && a.p115_ssoent === 'OPENAPI'),
    [accounts],
  )
  const selectedLocalFiles = useMemo(() => selectedEntries.filter((entry) => !entry.is_dir), [selectedEntries])
  const uploadMutation = useMutation({
    mutationFn: uploadLocalTo115,
    onSuccess: (_job, vars) => {
      setShowUploadPicker(false)
      setSelectedIds(new Set())
      notify({
        kind: 'ok',
        text: `已提交 ${vars.local_paths.length} 个文件的上传任务`,
        action: { label: '查看任务', onClick: () => void navigate({ to: '/tasks' }) },
      })
    },
    onError: (err) => showErr(err, '提交 115 上传任务失败'),
  })

  function handleOpenUploadTo115() {
    if (openApiAccounts.length === 0) {
      notify({ kind: 'err', text: '115 上传与秒传仅支持官方 OpenAPI 授权账号，请先在「网盘号池管理」绑定 OpenAPI 通道' })
      return
    }
    if (!openApiAccounts.some((a) => a.id === uploadAccountId)) {
      setUploadAccountId(openApiAccounts[0]?.id ?? '')
    }
    setShowUploadPicker(true)
  }

  const deleteMutation = useMutation({
    mutationFn: deleteFs,
    onSuccess: async (res) => {
      setDeleteTargets([])
      showOk(`已删除 ${res.affected} 个项目`)
      await refreshCurrentDir()
    },
    onError: (err) => showErr(err, '删除项目失败'),
  })

  function switchSource(next: FsSourceType) {
    setSelectedIds(new Set())
    setSearchInput('')
    setActiveQuery('')
    setPage(1)
    setSourceType(next)
    if (next === 'p115') {
      setCurrentPath('0')
    } else {
      const firstReady = localRoots.find((r) => r.exists)
      setCurrentPath(firstReady?.path ?? '')
    }
  }

  function navigateTo(nextPath: string) {
    setSelectedIds(new Set())
    setPage(1)
    setCurrentPath(nextPath)
  }

  function toggleRow(id: string) {
    setSelectedIds((prev) => {
      const next = new Set(prev)
      if (next.has(id)) next.delete(id)
      else next.add(id)
      return next
    })
  }

  function toggleSelectAllPage() {
    if (allOnPageSelected) {
      setSelectedIds(new Set())
    } else {
      setSelectedIds(new Set(items.map((item) => item.id)))
    }
  }

  function putSelectionToClipboard(mode: 'copy' | 'cut') {
    if (selectedEntries.length === 0) return
    setClipboard({
      mode,
      sourceType,
      accountId: sourceType === 'p115' ? accountId : undefined,
      paths: selectedEntries.map((e) => e.path),
      names: selectedEntries.map((e) => e.name),
    })
    showOk(
      `已${mode === 'copy' ? '复制' : '剪切'} ${selectedEntries.length} 个项目，切换到目标文件夹后可点击「粘贴到此目录」`,
    )
  }

  function handlePasteHere() {
    if (!clipboard || !resolvedPath) return
    if (clipboard.sourceType !== sourceType || clipboard.accountId !== (sourceType === 'p115' ? accountId : undefined)) {
      notify({ kind: 'err', text: '暂不支持跨存储源直接粘贴，请在同一个存储源内移动或复制' })
      return
    }
    if (sourceType === 'p115' && resolvedPath === '0') {
      notify({
        kind: 'err',
        text: '安全护栏：禁止直接粘贴到网盘根目录，请先进入具体子文件夹',
      })
      return
    }
    const payload = {
      source_type: sourceType,
      account_id: sourceType === 'p115' ? accountId : undefined,
      paths: clipboard.paths,
      target_dir: resolvedPath,
    }
    if (clipboard.mode === 'copy') {
      copyMutation.mutate(payload)
    } else {
      moveMutation.mutate(payload)
    }
  }

  const accountOptions: GlassSelectOption[] = accounts.map((a) => ({
    value: a.id,
    label: a.display_name,
    description: a.enabled ? `健康分 ${a.health_score}` : '已禁用',
  }))

  const clipboardMatchesCurrent =
    clipboard &&
    clipboard.sourceType === sourceType &&
    clipboard.accountId === (sourceType === 'p115' ? accountId : undefined)

  const breadcrumbs = listQuery.data?.breadcrumbs ?? []
  const currentDirDisplay =
    breadcrumbs.length > 0
      ? breadcrumbs.map((b) => b.name).join(' / ')
      : resolvedPath || '当前目录'

  function submitMkdir() {
    if (!mkdirName.trim()) return
    mkdirMutation.mutate({
      source_type: sourceType,
      account_id: sourceType === 'p115' ? accountId : undefined,
      parent_path: resolvedPath,
      name: mkdirName.trim(),
    })
  }

  function submitRename() {
    if (!renameTarget || !renameName.trim()) return
    renameMutation.mutate({
      source_type: sourceType,
      account_id: sourceType === 'p115' ? accountId : undefined,
      path: renameTarget.path,
      new_name: renameName.trim(),
    })
  }

  return (
    <AppShell
      user={user}
      title="文件管理"
      headerActions={
        <div className="flex items-center gap-2">
          {sourceType === 'p115' && accountId && (
            <>
              {!onDrive && (
                <Button onClick={() => setShowRecycleBin(true)}>
                  <TrashIcon size={14} />
                  <span>回收站</span>
                </Button>
              )}
              <Button onClick={() => setShowShareModal(true)}>
                <LinkIcon size={14} />
                <span>转存分享</span>
              </Button>
            </>
          )}
          <Button
            variant="primary"
            disabled={!resolvedPath || !canQueryList}
            onClick={() => {
              setMkdirName('')
              setShowMkdirModal(true)
            }}
          >
            <FolderPlusIcon size={14} />
            <span>新建文件夹</span>
          </Button>
        </div>
      }
    >
      <div className="space-y-4">
        {/* Top Source Switcher & Target Selector */}
        <section className="mrd-surface rounded-[22px] p-4 sm:p-5">
          <div className="flex flex-wrap items-center justify-between gap-3">
            <Segmented
              label="文件来源"
              value={sourceType}
              onChange={switchSource}
              options={[
                { value: 'p115', label: '云盘文件', icon: <CloudIcon size={14} /> },
                { value: 'local', label: '本地挂载目录', icon: <HardDriveIcon size={14} /> },
              ]}
            />

            {sourceType === 'p115' ? (
              <div className="w-full sm:w-72">
                {accounts.length > 0 ? (
                  <GlassSelect
                    ariaLabel="选择 115 账号"
                    value={accountId}
                    onChange={(nextId) => {
                      setAccountId(nextId)
                      setCurrentPath('0')
                      setPage(1)
                      setSelectedIds(new Set())
                    }}
                    options={accountOptions}
                    placeholder="请选择 115 账号"
                  />
                ) : (
                  <LinkButton variant="tonal" to="/storage">
                    暂无已绑定 115 账号，点击前往绑定 →
                  </LinkButton>
                )}
              </div>
            ) : (
              <div className="flex flex-wrap gap-1.5">
                {localRoots.map((root) => {
                  const active = resolvedPath.startsWith(root.path)
                  return (
                    <button
                      key={root.id}
                      type="button"
                      disabled={!root.exists}
                      onClick={() => navigateTo(root.path)}
                      className="inline-flex cursor-pointer items-center gap-1.5 rounded-xl px-3 py-1.5 text-xs font-medium disabled:cursor-not-allowed disabled:opacity-45"
                      style={{
                        backgroundColor: active ? 'var(--mrd-accent-soft)' : 'var(--mrd-bg-subtle)',
                        color: active ? 'var(--mrd-accent)' : 'var(--mrd-text-secondary)',
                      }}
                    >
                      <HardDriveIcon size={13} />
                      <span>{root.label}</span>
                      <span className="font-mono text-[10px] opacity-75">
                        {root.exists ? root.path : `${root.path} (未挂载)`}
                      </span>
                    </button>
                  )
                })}
              </div>
            )}
          </div>

          {/* Breadcrumbs + Search */}
          <div className="mt-4 flex flex-wrap items-center justify-between gap-3">
            <div className="flex min-w-0 flex-1 items-center gap-1.5 overflow-x-auto text-xs">
              <Button
                disabled={!listQuery.data?.parent_path}
                onClick={() => {
                  if (listQuery.data?.parent_path) {
                    navigateTo(listQuery.data.parent_path)
                  }
                }}
              >
                <ArrowUpIcon size={13} />
                <span>返回上级</span>
              </Button>

              <Button size="icon-sm" onClick={() => void listQuery.refetch()} title="刷新当前目录">
                <RefreshIcon size={14} />
              </Button>

              <FsBreadcrumbs breadcrumbs={breadcrumbs} onSelect={navigateTo} className="px-1" />
            </div>

            <form
              onSubmit={(e) => {
                e.preventDefault()
                setPage(1)
                setActiveQuery(searchInput.trim())
              }}
              className="flex w-full items-center gap-1.5 sm:w-auto"
            >
              <div className="relative flex-1 sm:w-52">
                <SearchIcon
                  size={14}
                  className="pointer-events-none absolute left-3 top-1/2 -translate-y-1/2"
                  style={{ color: 'var(--mrd-text-tertiary)' }}
                />
                <input
                  type="text"
                  value={searchInput}
                  onChange={(e) => setSearchInput(e.target.value)}
                  placeholder="在当前页/目录过滤文件名…"
                  className="mrd-input text-xs"
                  style={{ paddingLeft: '2.25rem' }}
                />
              </div>
              {activeQuery && (
                <Button
                  onClick={() => {
                    setSearchInput('')
                    setActiveQuery('')
                    setPage(1)
                  }}
                >
                  清除
                </Button>
              )}
            </form>
          </div>
        </section>

        {/* Clipboard Banner */}
        {clipboardMatchesCurrent && clipboard && (
          <div
            className="mrd-surface flex flex-wrap items-center justify-between gap-3 rounded-2xl px-4 py-3 text-xs"
            style={{ borderColor: 'var(--mrd-accent)' }}
          >
            <div className="flex items-center gap-2">
              <ClipboardIcon size={15} style={{ color: 'var(--mrd-accent)' }} />
              <span>
                剪贴板已暂存 <strong>{clipboard.paths.length}</strong> 个项目（
                {clipboard.mode === 'copy' ? '复制' : '剪切移动'}）：
                <span className="ml-1 opacity-75">
                  {clipboard.names.slice(0, 2).join('、')}
                  {clipboard.names.length > 2 ? ' 等' : ''}
                </span>
              </span>
            </div>
            <div className="flex items-center gap-2">
              <Button
                variant="primary"
                disabled={moveMutation.isPending || copyMutation.isPending}
                onClick={handlePasteHere}
              >
                {moveMutation.isPending || copyMutation.isPending ? '处理中…' : '粘贴到此目录'}
              </Button>
              <Button onClick={() => setClipboard(null)}>
                清空
              </Button>
            </div>
          </div>
        )}

        {/* Selection Batch Action Bar */}
        {selectedEntries.length > 0 && (
          <div className="mrd-surface flex flex-wrap items-center justify-between gap-2 rounded-2xl px-4 py-3 text-xs">
            <span className="font-semibold" style={{ color: 'var(--mrd-accent)' }}>
              已选中 {selectedEntries.length} 项
            </span>
            <div className="flex flex-wrap items-center gap-1.5">
              {!onDrive && (
                <Button onClick={() => putSelectionToClipboard('copy')}>
                  <CopyIcon size={13} />
                  <span>复制</span>
                </Button>
              )}
              <Button onClick={() => putSelectionToClipboard('cut')}>
                <ScissorsIcon size={13} />
                <span>剪切</span>
              </Button>
              {!onDrive && (
                <Button onClick={() => setTransferModalMode('copy')}>
                  <span>复制到…</span>
                </Button>
              )}
              {sourceType === 'local' && selectedLocalFiles.length > 0 && (
                <Button variant="primary" disabled={uploadMutation.isPending} onClick={handleOpenUploadTo115}>
                  <CloudIcon size={13} />
                  <span>上传 / 秒传到 115</span>
                </Button>
              )}
              <Button onClick={() => setTransferModalMode('move')}>
                <span>移动到…</span>
              </Button>
              {selectedEntries.length === 1 && (
                <Button
                  onClick={() => {
                    const only = selectedEntries[0]
                    if (only) {
                      setRenameTarget(only)
                      setRenameName(only.name)
                    }
                  }}
                >
                  <EditIcon size={13} />
                  <span>重命名</span>
                </Button>
              )}
              <Button variant="danger-soft" onClick={() => setDeleteTargets(selectedEntries)}>
                <TrashIcon size={13} />
                <span>删除</span>
              </Button>
            </div>
          </div>
        )}

        {/* File Table */}
        <section className="mrd-surface overflow-hidden rounded-[22px]">
          {!canQueryList ? (
            <div className="p-10 text-center text-xs" style={{ color: 'var(--mrd-text-secondary)' }}>
              {sourceType === 'p115'
                ? '请先绑定并选择一个 115 账号后再浏览云盘文件。'
                : '暂未检测到可用的本地挂载根目录。'}
            </div>
          ) : listQuery.isLoading ? (
            <div className="p-10 text-center text-xs" style={{ color: 'var(--mrd-text-tertiary)' }}>
              正在读取目录内容…
            </div>
          ) : listQuery.isError ? (
            <div className="p-10 text-center text-xs" style={{ color: 'var(--mrd-danger)' }}>
              {listQuery.error instanceof ApiClientError
                ? listQuery.error.detail
                : '加载目录失败，请检查网络或存储账号状态'}
            </div>
          ) : (
            <>
              <div className="overflow-x-auto">
                <table className="w-full border-collapse text-left text-xs">
                  <thead>
                    <tr
                      className="text-[11px] font-semibold"
                      style={{
                        color: 'var(--mrd-text-tertiary)',
                        borderBottom: '1px solid var(--mrd-border-subtle)',
                      }}
                    >
                      <th className="w-10 px-4 py-3">
                        <input
                          ref={selectAllRef}
                          type="checkbox"
                          checked={allOnPageSelected}
                          disabled={items.length === 0}
                          onChange={toggleSelectAllPage}
                          aria-label="全选本页文件"
                          className="h-4 w-4 cursor-pointer accent-blue-500"
                        />
                      </th>
                      <th className="px-3 py-3">名称</th>
                      <th className="w-28 px-3 py-3">大小</th>
                      <th className="hidden w-40 px-3 py-3 md:table-cell">修改时间</th>
                      <th className="w-24 px-4 py-3 text-right">操作</th>
                    </tr>
                  </thead>
                  <tbody>
                    {items.length === 0 ? (
                      <tr>
                        <td
                          colSpan={5}
                          className="px-4 py-12 text-center text-xs"
                          style={{ color: 'var(--mrd-text-tertiary)' }}
                        >
                          {activeQuery ? '没有匹配过滤条件的文件或文件夹' : '当前目录为空'}
                        </td>
                      </tr>
                    ) : (
                      items.map((entry) => {
                        const checked = selectedIds.has(entry.id)
                        const isVideo = entry.extension ? VIDEO_EXTS.has(entry.extension) : false
                        return (
                          <tr
                            key={entry.id}
                            className="transition-colors hover:bg-black/[0.03] dark:hover:bg-white/[0.03]"
                            style={{
                              borderBottom: '1px solid var(--mrd-border-subtle)',
                              backgroundColor: checked ? 'var(--mrd-accent-soft)' : 'transparent',
                            }}
                          >
                            <td className="px-4 py-2.5">
                              <input
                                type="checkbox"
                                checked={checked}
                                onChange={() => toggleRow(entry.id)}
                                aria-label={`选择 ${entry.name}`}
                                className="h-4 w-4 cursor-pointer accent-blue-500"
                              />
                            </td>
                            <td className="px-3 py-2.5">
                              <div className="flex min-w-0 items-center gap-2.5">
                                {entry.is_dir ? (
                                  <FolderIcon
                                    size={17}
                                    className="shrink-0"
                                    style={{ color: 'var(--mrd-accent)' }}
                                  />
                                ) : isVideo ? (
                                  <FilmIcon
                                    size={17}
                                    className="shrink-0"
                                    style={{ color: 'var(--mrd-success)' }}
                                  />
                                ) : (
                                  <FileIcon
                                    size={17}
                                    className="shrink-0"
                                    style={{ color: 'var(--mrd-text-tertiary)' }}
                                  />
                                )}
                                {entry.is_dir ? (
                                  <button
                                    type="button"
                                    onClick={() => navigateTo(entry.path)}
                                    className="cursor-pointer truncate text-left font-medium hover:underline"
                                  >
                                    {entry.name}
                                  </button>
                                ) : (
                                  <span className="truncate">{entry.name}</span>
                                )}
                              </div>
                            </td>
                            <td
                              className="px-3 py-2.5 font-mono text-[11px]"
                              style={{ color: 'var(--mrd-text-secondary)' }}
                            >
                              {entry.is_dir ? '文件夹' : formatBytes(entry.size_bytes)}
                            </td>
                            <td
                              className="hidden px-3 py-2.5 font-mono text-[11px] md:table-cell"
                              style={{ color: 'var(--mrd-text-tertiary)' }}
                            >
                              {formatMtime(entry.mtime_epoch)}
                            </td>
                            <td className="px-4 py-2.5 text-right">
                              <div className="inline-flex items-center gap-1">
                                <Button
                                  variant="ghost"
                                  size="icon-sm"
                                  onClick={() => {
                                    setRenameTarget(entry)
                                    setRenameName(entry.name)
                                  }}
                                  title="重命名"
                                >
                                  <EditIcon size={14} />
                                </Button>
                                <Button
                                  variant="ghost"
                                  size="icon-sm"
                                  onClick={() => setDeleteTargets([entry])}
                                  title="删除"
                                  style={{ color: 'var(--mrd-danger)' }}
                                >
                                  <TrashIcon size={14} />
                                </Button>
                              </div>
                            </td>
                          </tr>
                        )
                      })
                    )}
                  </tbody>
                </table>
              </div>

              {/* Pagination Footer */}
              <div className="flex flex-wrap items-center justify-between gap-3 px-4 py-3 text-xs">
                <div style={{ color: 'var(--mrd-text-tertiary)' }}>
                  共 <strong style={{ color: 'var(--mrd-text-primary)' }}>{totalItems}</strong> 项 · 第{' '}
                  {page} / {totalPages} 页
                </div>
                <div className="flex flex-wrap items-center gap-2">
                  <div className="w-36">
                    <GlassSelect
                      ariaLabel="每页条数"
                      value={String(pageSize)}
                      onChange={(nextSize) => {
                        setPageSize(Number(nextSize))
                        setPage(1)
                        setSelectedIds(new Set())
                      }}
                      options={PAGE_SIZE_OPTIONS}
                    />
                  </div>
                  <Button
                    disabled={page <= 1}
                    onClick={() => {
                      setPage((p) => Math.max(1, p - 1))
                      setSelectedIds(new Set())
                    }}
                  >
                    上一页
                  </Button>
                  <Button
                    disabled={page >= totalPages}
                    onClick={() => {
                      setPage((p) => Math.min(totalPages, p + 1))
                      setSelectedIds(new Set())
                    }}
                  >
                    下一页
                  </Button>
                </div>
              </div>
            </>
          )}
        </section>
      </div>

      {/* Move / Copy Destination Picker */}
      <PathPickerModal
        open={transferModalMode !== null}
        onClose={() => setTransferModalMode(null)}
        sourceType={sourceType}
        accountId={sourceType === 'p115' ? accountId : undefined}
        initialPath={resolvedPath}
        title={transferModalMode === 'move' ? '选择移动目标文件夹' : '选择复制目标文件夹'}
        description={`将把已选中的 ${selectedEntries.length} 个项目${transferModalMode === 'move' ? '移动' : '复制'}到此目录`}
        forbidRootZero={sourceType === 'p115'}
        confirmLabel={transferModalMode === 'move' ? '移动到此处' : '复制到此处'}
        onSelect={(choice) => {
          const paths = selectedEntries.map((e) => e.path)
          const payload = {
            source_type: sourceType,
            account_id: sourceType === 'p115' ? accountId : undefined,
            paths,
            target_dir: choice.path,
          }
          if (transferModalMode === 'move') {
            moveMutation.mutate(payload)
          } else {
            copyMutation.mutate(payload)
          }
        }}
      />

      <Dialog
        open={showMkdirModal}
        onClose={() => setShowMkdirModal(false)}
        title="新建文件夹"
        subtitle={currentDirDisplay}
        footer={
          <>
            <Button onClick={() => setShowMkdirModal(false)}>取消</Button>
            <Button variant="primary" disabled={!mkdirName.trim() || mkdirMutation.isPending} onClick={submitMkdir}>
              {mkdirMutation.isPending ? '创建中…' : '创建'}
            </Button>
          </>
        }
      >
        <input
          type="text"
          autoFocus
          aria-label="文件夹名称"
          value={mkdirName}
          onChange={(e) => setMkdirName(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === 'Enter') submitMkdir()
          }}
          placeholder="文件夹名称"
          className="mrd-input"
        />
      </Dialog>

      <Dialog
        open={renameTarget !== null}
        onClose={() => setRenameTarget(null)}
        title="重命名"
        subtitle={renameTarget?.name}
        footer={
          <>
            <Button onClick={() => setRenameTarget(null)}>取消</Button>
            <Button variant="primary" disabled={!renameName.trim() || renameMutation.isPending} onClick={submitRename}>
              {renameMutation.isPending ? '保存中…' : '保存'}
            </Button>
          </>
        }
      >
        <input
          type="text"
          autoFocus
          aria-label="新名称"
          value={renameName}
          onChange={(e) => setRenameName(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === 'Enter') submitRename()
          }}
          className="mrd-input"
        />
      </Dialog>

      <ConfirmDialog
        open={deleteTargets.length > 0}
        onClose={() => setDeleteTargets([])}
        onConfirm={() =>
          deleteMutation.mutate({
            source_type: sourceType,
            account_id: sourceType === 'p115' ? accountId : undefined,
            paths: deleteTargets.map((item) => item.path),
          })
        }
        title={`删除 ${deleteTargets.length} 项`}
        confirmLabel={deleteMutation.isPending ? '删除中…' : '删除'}
        pending={deleteMutation.isPending}
        danger
      >
        <ul className="max-h-48 space-y-1 overflow-y-auto rounded-xl p-3" style={{ backgroundColor: 'var(--mrd-bg-subtle)' }}>
          {deleteTargets.map((item) => (
            <li key={item.id} className="truncate font-medium" style={{ color: 'var(--mrd-text-primary)' }}>
              {item.name}
            </li>
          ))}
        </ul>
        <p className="mt-3">
          {sourceType === 'p115' ? `可以在${onDrive ? '网盘' : ' 115 '}回收站中找回。` : '本地文件删除后无法撤销。'}
        </p>
      </ConfirmDialog>

      <PathPickerModal
        open={showUploadPicker && Boolean(uploadAccountId)}
        onClose={() => setShowUploadPicker(false)}
        sourceType="p115"
        accountId={uploadAccountId}
        title={`上传 ${selectedLocalFiles.length} 个本地文件到 115`}
        description="选择目标子目录；支持官方 OpenAPI 秒传与 OSS 分片上传"
        extra={
          openApiAccounts.length > 1 && (
            <GlassSelect
              ariaLabel="选择上传目标 OpenAPI 账号"
              value={uploadAccountId}
              onChange={setUploadAccountId}
              options={openApiAccounts.map((a) => ({ value: a.id, label: a.display_name, description: a.p115_uid ? `UID ${a.p115_uid}` : 'OpenAPI' }))}
            />
          )
        }
        forbidRootZero
        confirmLabel={uploadMutation.isPending ? '正在提交…' : '上传到此目录'}
        onSelect={(choice) => {
          uploadMutation.mutate({
            account_id: uploadAccountId,
            local_paths: selectedLocalFiles.map((f) => f.path),
            target_cid: choice.id,
            target_dir_label: choice.displayPath,
          })
        }}
      />
      <AnimatePresence>
        {showShareModal && accountId && (
          <ShareReceiveModal
            accountId={accountId}
            currentDir={{
              cid: resolvedPath || '0',
              label: breadcrumbs[breadcrumbs.length - 1]?.name ?? '网盘根目录',
            }}
            onClose={() => setShowShareModal(false)}
            onReceived={() => void queryClient.invalidateQueries({ queryKey: ['fs', 'list'] })}
          />
        )}
        {showRecycleBin && accountId && (
          <RecycleBinModal
            accountId={accountId}
            onClose={() => setShowRecycleBin(false)}
            onRestored={() => void queryClient.invalidateQueries({ queryKey: ['fs', 'list'] })}
          />
        )}
      </AnimatePresence>
    </AppShell>
  )
}
