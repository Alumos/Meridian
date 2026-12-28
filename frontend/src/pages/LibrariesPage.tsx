import { useState } from 'react'
import { useMutation, useQueries, useQuery, useQueryClient } from '@tanstack/react-query'
import { Link, useNavigate } from '@tanstack/react-router'
import { Button, LinkButton } from '../components/Button'
import { AppShell } from '../components/AppShell'
import { Dialog } from '../components/Dialog'
import { DeliveryModeCards } from '../components/DeliveryModeCards'
import { GlassSelect } from '../components/GlassSelect'
import { OrganizeAuditTable, outcomeToAuditRow } from '../components/OrganizeAuditTable'
import {
  ActivityIcon,
  CheckIcon,
  CloudIcon,
  EditIcon,
  FilmIcon,
  FolderIcon,
  RefreshIcon,
  SlidersIcon,
  SparklesIcon,
  XIcon,
} from '../components/Icons'
import { PathPickerModal } from '../components/PathPickerModal'
import { notify } from '../components/Toaster'
import { errorText } from '../lib/format'
import {
  bootstrapCloudWorkspace,
  fetchAccounts,
  fetchCloudWorkspace,
  isPluginDrive,
  fetchLibraries,
  fetchMediaProbeSettings,
  fetchPresets,
  fetchStoragePaths,
  previewClassifyLibraries,
  syncLibrariesFromPreset,
  triggerMediaScan,
  updateCloudWorkspace,
  updateLibrary,
  type CloudWorkspaceConfig,
  type LibraryDeliveryMode,
  type LibraryRecord,
  type OrganizeActionMode,
  type OrganizeBatchReport,
  type ScanSourceMode,
  type SessionUserInfo,
} from '../lib/api'

const EMPTY_CLOUD_WORKSPACE: CloudWorkspaceConfig = {
  account_id: null,
  pending_cid: null,
  pending_path: null,
  library_root_cid: null,
  library_root_path: null,
  unrecognized_cid: null,
  unrecognized_path: null,
  move_unrecognized_on_organize: true,
}

const CLOUD_ACTION_LABELS: Record<string, string> = {
  move_and_rename: '网盘自动整理',
  in_place_keep: '网盘文件不动',
  hardlink: '本地硬链接',
  copy: '本地拷贝',
  zero_byte_share_virtual: '分享秒传索引',
}

function formatLibraryCategory(lib: LibraryRecord): string {
  switch (lib.name) {
    case '少儿':
      return '少儿频道'
    case '纪录片':
      return '纪录片'
    case '综艺':
      return '综艺节目'
    case '动画电影':
      return '动画电影'
    case '华语电影':
    case '外语电影':
      return '电影'
    case '国产剧':
    case '日韩剧':
    case '欧美剧':
      return '电视剧'
    case '国漫':
    case '日番':
    case '欧美动漫':
      return '动画番剧'
    default:
      switch (lib.media_kind) {
        case 'movie':
          return '电影'
        case 'tv':
          return '剧集'
        case 'anime':
          return '动画'
        default:
          return lib.media_kind
      }
  }
}

function classifySubdirHint(lib: LibraryRecord): string {
  switch (lib.name) {
    case '华语电影':
      return '电影/华语电影'
    case '外语电影':
      return '电影/外语电影'
    case '动画电影':
      return '电影/动画电影'
    case '国漫':
      return '动画/国漫'
    case '日番':
      return '动画/日番'
    case '欧美动漫':
      return '动画/欧美动漫'
    case '国产剧':
      return '剧集/国产剧'
    case '日韩剧':
      return '剧集/日韩剧'
    case '欧美剧':
      return '剧集/欧美剧'
    default:
      return lib.name
  }
}

function shortCloudFolderLabel(fullPath: string | null | undefined, fallback: string): string {
  if (!fullPath?.trim()) return fallback
  const clean = fullPath.replace(/^(?:115 )?网盘根目录\s*\/\s*/, '').trim()
  return clean || fallback
}

function readArtifactString(lib: LibraryRecord | null | undefined, key: string): string | null {
  const val = lib?.local_artifacts?.[key]
  return typeof val === 'string' && val.trim() ? val.trim() : null
}

function resolveCloudPathLabel(
  cid: string | null | undefined,
  cloudWs: CloudWorkspaceConfig,
  lib?: LibraryRecord | null,
): string {
  const clean = cid?.trim()
  if (!clean) return ''
  if (cloudWs.pending_cid === clean && cloudWs.pending_path) return cloudWs.pending_path
  if (cloudWs.library_root_cid === clean && cloudWs.library_root_path) {
    return cloudWs.library_root_path
  }
  if (cloudWs.unrecognized_cid === clean && cloudWs.unrecognized_path) {
    return cloudWs.unrecognized_path
  }
  if (lib?.pending_cid === clean) {
    const saved = readArtifactString(lib, 'pending_path')
    if (saved) return saved
  }
  if (lib?.target_root_cid === clean) {
    const saved = readArtifactString(lib, 'target_root_path')
    if (saved) return saved
  }
  return '已选网盘文件夹'
}

function formatCloudBindingSummary(
  lib: LibraryRecord,
  cloudWs: CloudWorkspaceConfig,
): { configured: boolean; text: string; title: string } {
  if (lib.cloud_action === 'hardlink' || lib.cloud_action === 'copy') {
    return {
      configured: true,
      text: '仅本地整理',
      title: `当前整理方式为「${CLOUD_ACTION_LABELS[lib.cloud_action] ?? lib.cloud_action}」`,
    }
  }
  if (lib.target_root_cid) {
    const savedTarget = readArtifactString(lib, 'target_root_path')
    const savedPending = readArtifactString(lib, 'pending_path')
    const targetName = savedTarget
      ? shortCloudFolderLabel(savedTarget, '独立目标目录')
      : '已独立绑定目标文件夹'
    const pendingName = savedPending ? shortCloudFolderLabel(savedPending, '独立源目录') : null
    return {
      configured: true,
      text: lib.pending_cid
        ? pendingName
          ? `${pendingName} → ${targetName}`
          : `已独立绑定目录 · ${targetName}`
        : targetName,
      title: `目标文件夹 ID: ${lib.target_root_cid}${lib.pending_cid ? `，待整理 ID: ${lib.pending_cid}` : ''}`,
    }
  }
  if (cloudWs.library_root_cid) {
    const rootName = shortCloudFolderLabel(cloudWs.library_root_path, '媒体库')
    const subDir = classifySubdirHint(lib)
    return {
      configured: true,
      text: `${rootName} / ${subDir}`,
      title: `继承上方「默认工作目录」，整理后自动归入 ${rootName} / ${subDir}`,
    }
  }
  if (lib.pending_cid) {
    const savedPending = readArtifactString(lib, 'pending_path')
    const pendingLabel = savedPending
      ? shortCloudFolderLabel(savedPending, '待整理目录')
      : '已选待整理文件夹'
    return {
      configured: false,
      text: `已选源目录 ${pendingLabel} · 缺少目标目录`,
      title: `当前待整理目录 ID: ${lib.pending_cid}；请在上方设置全局整理后媒体库根目录或单独绑定目标目录`,
    }
  }
  return {
    configured: false,
    text: '未配置 · 请先设置默认目录',
    title: '尚未设置默认工作目录，也未为该分库单独绑定网盘文件夹',
  }
}

export function LibrariesPage({ user }: { user: SessionUserInfo }) {
  const navigate = useNavigate()
  const queryClient = useQueryClient()

  const [wsDraft, setWsDraft] = useState<CloudWorkspaceConfig | null>(null)
  const [wsPicker, setWsPicker] = useState<'pending' | 'library' | 'unrecognized' | null>(null)
  const [wsOpen, setWsOpen] = useState(false)
  const closeWs = () => {
    setWsOpen(false)
    setWsDraft(null)
  }

  const [showSyncPanel, setShowSyncPanel] = useState(false)
  const [rootPath, setRootPath] = useState('/media')
  const [deliveryMode, setDeliveryMode] = useState<LibraryDeliveryMode>('strm')
  const [syncError, setSyncError] = useState<string | null>(null)
  const [pickSyncRoot, setPickSyncRoot] = useState(false)

  const [editingLib, setEditingLib] = useState<LibraryRecord | null>(null)
  const [editRootPath, setEditRootPath] = useState('')
  const [editPendingCid, setEditPendingCid] = useState('')
  const [editPendingPath, setEditPendingPath] = useState('')
  const [editTargetCid, setEditTargetCid] = useState('')
  const [editTargetPath, setEditTargetPath] = useState('')
  const [editAccountId, setEditAccountId] = useState('')
  const [editCloudAction, setEditCloudAction] = useState('move_and_rename')
  const [editError, setEditError] = useState<string | null>(null)
  const [libPicker, setLibPicker] = useState<'root_path' | 'pending_cid' | 'target_root_cid' | null>(null)

  const [scanOpen, setScanOpen] = useState(false)
  const [scanSourceMode, setScanSourceMode] = useState<ScanSourceMode>('library')
  const [scanActionMode, setScanActionMode] = useState<OrganizeActionMode>('dry_run')
  const [scanLibraryId, setScanLibraryId] = useState<string>('')
  const [scanAccountId, setScanAccountId] = useState<string>('')
  const [scanRemoteCid, setScanRemoteCid] = useState('')
  const [scanRemotePath, setScanRemotePath] = useState('')
  const [scanLocalDir, setScanLocalDir] = useState('')
  const [scanRunProbe, setScanRunProbe] = useState(false)
  const [scanPicker, setScanPicker] = useState<'p115' | 'local' | null>(null)
  const [scanError, setScanError] = useState<string | null>(null)
  const [dryRunReport, setDryRunReport] = useState<OrganizeBatchReport | null>(null)

  const librariesQuery = useQuery({
    queryKey: ['libraries', 'list'],
    queryFn: fetchLibraries,
  })

  const accountsQuery = useQuery({
    queryKey: ['accounts', 'list'],
    queryFn: fetchAccounts,
  })

  const presetsQuery = useQuery({
    queryKey: ['presets', 'all'],
    queryFn: fetchPresets,
  })

  const storagePathsQuery = useQuery({
    queryKey: ['settings', 'storage-paths'],
    queryFn: fetchStoragePaths,
  })

  const cloudWorkspaceQuery = useQuery({
    queryKey: ['settings', 'cloud-workspace'],
    queryFn: () => fetchCloudWorkspace(),
  })

  const mediaProbeQuery = useQuery({
    queryKey: ['settings', 'media-probe'],
    queryFn: fetchMediaProbeSettings,
  })

  const accounts = accountsQuery.data ?? []
  const primaryAccount =
    accounts.find((a) => a.account_role === 'primary' && a.enabled && !isPluginDrive(a)) ??
    accounts.find((a) => a.enabled) ??
    accounts[0]
  // 115 accounts share one set of default folders; every plugin drive has its own.
  const drives = accounts.filter(isPluginDrive)
  const driveWsQueries = useQueries({
    queries: drives.map((d) => ({
      queryKey: ['settings', 'cloud-workspace', d.id],
      queryFn: () => fetchCloudWorkspace(d.id),
    })),
  })
  const workspaceOf = (accountId: string | null | undefined) => {
    const index = drives.findIndex((d) => d.id === accountId)
    return index < 0 ? cloudWorkspaceQuery.data : driveWsQueries[index]?.data
  }
  const crossesDrives = (from: string, to: string) =>
    from !== to && drives.some((d) => d.id === from || d.id === to)
  const savedWs = workspaceOf(primaryAccount?.id)
  const scanWs = workspaceOf(scanAccountId)
  const workspaceFor = (lib: LibraryRecord) =>
    drives.some((d) => d.id === lib.storage_account_id)
      ? (workspaceOf(lib.storage_account_id) ?? EMPTY_CLOUD_WORKSPACE)
      : cloudWs
  const cloudWs: CloudWorkspaceConfig = wsDraft ?? savedWs ?? EMPTY_CLOUD_WORKSPACE
  // The folders of a 115 account that was removed wait for another to be chosen.
  const accountGone = (ws: CloudWorkspaceConfig | undefined) =>
    accountsQuery.isSuccess &&
    !!ws?.account_id &&
    !accounts.some((a) => a.id === ws.account_id) &&
    accounts.some((a) => !isPluginDrive(a))
  const effectiveWsAccountId = accountGone(cloudWs)
    ? ''
    : (accounts.find((a) => a.id === cloudWs.account_id)?.id ?? primaryAccount?.id ?? '')
  const uidOf = (accountId: string | null) => accounts.find((a) => a.id === accountId)?.p115_uid

  function chooseWsAccount(accountId: string) {
    const from = uidOf(cloudWs.account_id) ?? cloudWs.account_uid
    const to = uidOf(accountId)
    const folders = crossesDrives(effectiveWsAccountId, accountId)
      ? (workspaceOf(accountId) ?? EMPTY_CLOUD_WORKSPACE)
      : from && to && from !== to
        ? { ...EMPTY_CLOUD_WORKSPACE, move_unrecognized_on_organize: cloudWs.move_unrecognized_on_organize }
        : cloudWs
    setWsDraft({ ...folders, account_id: accountId })
  }

  const saveWorkspaceMutation = useMutation({
    mutationFn: updateCloudWorkspace,
    onSuccess: async () => {
      await queryClient.invalidateQueries({ queryKey: ['settings', 'cloud-workspace'] })
      closeWs()
      notify({ kind: 'ok', text: '已保存默认目录。' })
    },
    onError: (err) => {
      notify({
        kind: 'err',
        text: errorText(err, '保存默认工作目录失败'),
      })
    },
  })

  const bootstrapWorkspaceMutation = useMutation({
    mutationFn: () =>
      bootstrapCloudWorkspace({
        account_id: effectiveWsAccountId || undefined,
        move_unrecognized_on_organize: cloudWs.move_unrecognized_on_organize,
      }),
    onSuccess: async () => {
      await queryClient.invalidateQueries({ queryKey: ['settings', 'cloud-workspace'] })
      closeWs()
      notify({
        kind: 'ok',
        text: '已在网盘根目录就绪「Meridian待整理」「Meridian媒体库」「Meridian未识别」三个默认工作目录。',
      })
    },
    onError: (err) => {
      notify({
        kind: 'err',
        text: errorText(err, '自动创建推荐目录失败'),
      })
    },
  })

  const updateLibMutation = useMutation({
    mutationFn: ({
      libraryId,
      payload,
    }: {
      libraryId: string
      payload: {
        root_path?: string
        cloud_action?: string
        pending_cid?: string | null
        target_root_cid?: string | null
        storage_account_id?: string | null
        local_artifacts?: Record<string, unknown>
      }
    }) => updateLibrary(libraryId, payload),
    onSuccess: async (updated) => {
      setEditError(null)
      setEditingLib(null)
      notify({ kind: 'ok', text: `已更新媒体库「${updated.name}」的目录与整理方式` })
      await queryClient.invalidateQueries({ queryKey: ['libraries'] })
      await queryClient.invalidateQueries({ queryKey: ['system', 'overview'] })
    },
    onError: (err) => {
      setEditError(errorText(err, '保存媒体库目录失败'))
    },
  })

  const scanMutation = useMutation({
    mutationFn: triggerMediaScan,
    onSuccess: async (res) => {
      setScanError(null)
      if (res.mode === 'dry_run') {
        setDryRunReport(res.report)
      } else {
        setDryRunReport(null)
        setScanOpen(false)
        notify({ kind: 'ok', text: `已创建后台任务「${res.task.label}」，可在「入库与整理」页面实时追踪进度` })
        await queryClient.invalidateQueries({ queryKey: ['media', 'tasks'] })
        await queryClient.invalidateQueries({ queryKey: ['libraries'] })
        await navigate({ to: '/organize' })
      }
    },
    onError: (err) => {
      setScanError(errorText(err, '触发扫库失败'))
    },
  })

  function openScanDialog(lib?: LibraryRecord, initialMode: OrganizeActionMode = 'dry_run') {
    setScanError(null)
    setDryRunReport(null)
    setScanActionMode(initialMode)
    setScanRunProbe(Boolean(mediaProbeQuery.data?.settings.auto_probe_on_ingest))
    if (lib) {
      const initialCid = lib.pending_cid ?? lib.target_root_cid ?? workspaceFor(lib).pending_cid ?? ''
      setScanSourceMode('library')
      setScanLibraryId(lib.id)
      setScanAccountId(lib.storage_account_id ?? effectiveWsAccountId)
      setScanRemoteCid(initialCid)
      setScanRemotePath(resolveCloudPathLabel(initialCid, workspaceFor(lib), lib))
      setScanLocalDir(lib.root_path)
    } else {
      const initialCid = cloudWs.pending_cid ?? ''
      setScanSourceMode(effectiveWsAccountId ? 'p115_dir' : 'local_dir')
      setScanLibraryId(libraries[0]?.id ?? '')
      setScanAccountId(effectiveWsAccountId)
      setScanRemoteCid(initialCid)
      setScanRemotePath(resolveCloudPathLabel(initialCid, cloudWs))
      setScanLocalDir('')
    }
    setScanOpen(true)
  }

  const syncMutation = useMutation({
    mutationFn: syncLibrariesFromPreset,
    onSuccess: async (libs) => {
      setSyncError(null)
      setShowSyncPanel(false)
      notify({ kind: 'ok', text: `已根据当前分类预设成功同步为 ${libs.length} 个媒体库` })
      await queryClient.invalidateQueries({ queryKey: ['libraries'] })
      await queryClient.invalidateQueries({ queryKey: ['system', 'overview'] })
    },
    onError: (err) => {
      setSyncError(errorText(err, '同步媒体库失败'))
    },
  })

  const classifyPreset = presetsQuery.data?.find((p) => p.domain === 'classify')
  const targetPreview = classifyPreset
    ? previewClassifyLibraries(classifyPreset.effective_config, rootPath)
    : []
  const libraries = librariesQuery.data ?? []

  function saveLibraryDirs() {
    if (!editingLib) return
    updateLibMutation.mutate({
      libraryId: editingLib.id,
      payload: {
        root_path: editRootPath,
        cloud_action: editCloudAction,
        pending_cid: editPendingCid.trim() || null,
        target_root_cid: editTargetCid.trim() || null,
        storage_account_id: editAccountId || null,
        local_artifacts: {
          ...(editingLib.local_artifacts ?? {}),
          pending_path: editPendingCid.trim() ? editPendingPath || null : null,
          target_root_path: editTargetCid.trim() ? editTargetPath || null : null,
        },
      },
    })
  }

  function runScan() {
    scanMutation.mutate({
      source_mode: scanSourceMode,
      action_mode: scanActionMode,
      library_id: scanSourceMode === 'library' ? scanLibraryId || undefined : undefined,
      account_id: scanAccountId || undefined,
      remote_cid: scanRemoteCid.trim() || undefined,
      local_dir: scanLocalDir.trim() || undefined,
      run_probe: scanRunProbe,
    })
  }

  return (
    <AppShell
      user={user}
      title="媒体库目录"
      headerActions={
        <div className="flex flex-wrap items-center gap-2">
          <Button onClick={() => openScanDialog()}>
            <ActivityIcon size={14} />
            <span>扫描 / 整理目录</span>
          </Button>
          <Button
            variant="primary"
            onClick={() => {
              setSyncError(null)
              setShowSyncPanel(true)
            }}
          >
            <RefreshIcon size={14} />
            <span>按当前分类预设同步媒体库</span>
          </Button>
        </div>
      }
    >
      <div className="space-y-5">
        <section className="mrd-surface flex flex-wrap items-center gap-x-6 gap-y-4 rounded-[22px] p-4 sm:px-5">
          <dl className="grid min-w-0 flex-1 basis-96 grid-cols-2 gap-x-6 gap-y-3 text-xs xl:grid-cols-4">
            {[
              { label: '待整理', value: savedWs?.pending_path ?? (savedWs?.pending_cid ? '已选网盘文件夹' : null) },
              { label: '媒体库', value: savedWs?.library_root_path ?? (savedWs?.library_root_cid ? '已选网盘文件夹' : null) },
              { label: '未识别', value: savedWs?.unrecognized_path ?? (savedWs?.unrecognized_cid ? '已选网盘文件夹' : null) },
            ].map(({ label, value }) => (
              <div key={label} className="min-w-0">
                <dt style={{ color: 'var(--mrd-text-tertiary)' }}>{label}</dt>
                <dd
                  className="mt-0.5 truncate font-medium"
                  title={value ?? undefined}
                  style={value || !savedWs ? undefined : { color: 'var(--mrd-warning)' }}
                >
                  {value ? shortCloudFolderLabel(value, value) : savedWs ? '未设置' : '…'}
                </dd>
              </div>
            ))}
            {storagePathsQuery.data?.config && (
              <div className="min-w-0">
                <dt style={{ color: 'var(--mrd-text-tertiary)' }}>
                  STRM{storagePathsQuery.data.config.external_export_enabled ? '' : '（未开启）'}
                </dt>
                <dd className="mt-0.5 truncate font-medium">
                  <Link to="/settings" className="hover:underline">
                    {storagePathsQuery.data.config.strm_root_dir}
                  </Link>
                </dd>
              </div>
            )}
          </dl>
          <div className="flex shrink-0 items-center gap-2">
            {savedWs?.pending_cid && !accountGone(savedWs) && (
              <Button variant="tonal" onClick={() => openScanDialog(undefined, 'organize')}>
                <ActivityIcon size={13} />
                <span>整理待整理目录</span>
              </Button>
            )}
            <Button
              variant={accountGone(savedWs) ? 'primary' : undefined}
              disabled={!savedWs}
              onClick={() => setWsOpen(true)}
            >
              <EditIcon size={13} />
              <span>{accountGone(savedWs) ? '重新选择工作账号' : '默认目录'}</span>
            </Button>
          </div>
        </section>

        <div className="grid gap-3.5 sm:grid-cols-2 lg:grid-cols-3">
          {libraries.map((lib) => {
            const categoryLabel = formatLibraryCategory(lib)
            const actionLabel = CLOUD_ACTION_LABELS[lib.cloud_action] ?? lib.cloud_action
            const cloudInfo = formatCloudBindingSummary(lib, workspaceFor(lib))

            return (
              <div key={lib.id} className="mrd-surface flex flex-col justify-between rounded-[20px] p-4 sm:p-5">
                <div>
                  {/* Header: Prominent Library Name + Count */}
                  <div className="flex items-start justify-between gap-2">
                    <div className="flex min-w-0 items-center gap-2.5">
                      <div
                        className="flex h-9 w-9 shrink-0 items-center justify-center rounded-xl"
                        style={{ backgroundColor: 'var(--mrd-accent-soft)', color: 'var(--mrd-accent)' }}
                      >
                        <FilmIcon size={17} />
                      </div>
                      <h3 className="truncate text-base font-semibold leading-snug">{lib.name}</h3>
                    </div>

                    <span
                      className="shrink-0 whitespace-nowrap rounded-full px-2.5 py-0.5 text-[11px] font-medium"
                      style={{ backgroundColor: 'var(--mrd-bg-subtle)', color: 'var(--mrd-text-secondary)' }}
                    >
                      已入库 {lib.item_count ?? 0} 部
                    </span>
                  </div>

                  {/* Single-Line Category + Action Pills */}
                  <div className="mt-2 flex flex-wrap items-center gap-1.5 text-[11px]">
                    <span
                      className="whitespace-nowrap rounded-md px-2 py-0.5 font-medium"
                      style={{ backgroundColor: 'var(--mrd-accent-soft)', color: 'var(--mrd-accent)' }}
                    >
                      {categoryLabel}
                    </span>
                    <span
                      className="whitespace-nowrap rounded-md px-2 py-0.5"
                      style={{ backgroundColor: 'var(--mrd-bg-subtle)', color: 'var(--mrd-text-secondary)' }}
                    >
                      {actionLabel}
                    </span>
                  </div>

                  {/* Crystal-Clear Cloud vs Local Folder Mapping */}
                  <div
                    className="mt-3.5 grid grid-cols-[72px_minmax(0,1fr)] items-center gap-x-2.5 gap-y-2 rounded-2xl p-3 text-[11px]"
                    style={{ backgroundColor: 'var(--mrd-bg-subtle)' }}
                  >
                    <span
                      className="inline-flex items-center gap-1.5 whitespace-nowrap font-medium"
                      style={{ color: 'var(--mrd-text-secondary)' }}
                    >
                      <CloudIcon size={13} />
                      <span>网盘</span>
                    </span>
                    <span
                      className="truncate font-medium"
                      title={cloudInfo.title}
                      style={{
                        color: cloudInfo.configured ? 'var(--mrd-text-primary)' : 'var(--mrd-text-tertiary)',
                      }}
                    >
                      {cloudInfo.text}
                    </span>

                    <span
                      className="inline-flex items-center gap-1.5 whitespace-nowrap font-medium"
                      style={{ color: 'var(--mrd-text-secondary)' }}
                    >
                      <FolderIcon size={13} />
                      <span>本地目录</span>
                    </span>
                    <span
                      className="truncate font-mono"
                      title={`本地片源或可选 .strm/.nfo 外投对应目录：${lib.root_path}`}
                      style={{ color: 'var(--mrd-text-primary)' }}
                    >
                      {lib.root_path}
                    </span>
                  </div>
                </div>

                {/* Card Footer Actions */}
                <div className="mt-3.5 flex items-center justify-end gap-1.5">
                  <Button variant="tonal" size="sm" onClick={() => openScanDialog(lib)}>
                    <ActivityIcon size={12} />
                    <span>扫描</span>
                  </Button>
                  <Button
                    size="sm"
                    onClick={() => {
                      setEditAccountId(lib.storage_account_id ?? effectiveWsAccountId)
                      setEditRootPath(lib.root_path)
                      const nextPending = lib.pending_cid ?? ''
                      const nextTarget = lib.target_root_cid ?? ''
                      setEditPendingCid(nextPending)
                      setEditPendingPath(resolveCloudPathLabel(nextPending, workspaceFor(lib), lib))
                      setEditTargetCid(nextTarget)
                      setEditTargetPath(resolveCloudPathLabel(nextTarget, workspaceFor(lib), lib))
                      setEditCloudAction(lib.cloud_action || 'move_and_rename')
                      setEditError(null)
                      setEditingLib(lib)
                    }}
                  >
                    <EditIcon size={12} />
                    <span>配置目录</span>
                  </Button>
                </div>
              </div>
            )
          })}
        </div>
      </div>

      <Dialog
        open={wsOpen}
        onClose={closeWs}
        title="默认目录"
        subtitle="没有单独配置目录的媒体库都沿用这里"
        footer={
          <>
            <Button
              variant="tonal"
              className="mr-auto"
              disabled={!effectiveWsAccountId || bootstrapWorkspaceMutation.isPending}
              onClick={() => bootstrapWorkspaceMutation.mutate()}
            >
              <SparklesIcon size={13} />
              <span>{bootstrapWorkspaceMutation.isPending ? '正在创建…' : '自动创建'}</span>
            </Button>
            <Button onClick={closeWs}>取消</Button>
            <Button
              variant="primary"
              disabled={saveWorkspaceMutation.isPending || accountGone(cloudWs)}
              onClick={() => saveWorkspaceMutation.mutate({ ...cloudWs, account_id: effectiveWsAccountId || null })}
            >
              {saveWorkspaceMutation.isPending ? '保存中…' : '保存'}
            </Button>
          </>
        }
      >
        <div className="space-y-4 text-xs">
          {accounts.length > 0 && (
            <div>
              <p className="mb-1 font-medium">工作账号</p>
              <GlassSelect
                ariaLabel="默认工作账号"
                value={effectiveWsAccountId}
                onChange={chooseWsAccount}
                options={accounts.map((a) => ({
                  value: a.id,
                  label: a.display_name,
                  badge: isPluginDrive(a) ? '插件' : a.account_role === 'primary' ? '主号' : '辅号',
                }))}
              />
            </div>
          )}
          <CloudFolderRow
            label="待整理"
            hint="新转存的影片放在这里，扫描时默认读取"
            cid={cloudWs.pending_cid}
            path={cloudWs.pending_path}
            disabled={!effectiveWsAccountId}
            onPick={() => setWsPicker('pending')}
            onClear={() => setWsDraft({ ...cloudWs, pending_cid: null, pending_path: null })}
          />
          <CloudFolderRow
            label="媒体库"
            hint="识别成功后按分类归入这里的子目录"
            cid={cloudWs.library_root_cid}
            path={cloudWs.library_root_path}
            disabled={!effectiveWsAccountId}
            onPick={() => setWsPicker('library')}
            onClear={() => setWsDraft({ ...cloudWs, library_root_cid: null, library_root_path: null })}
          />
          <CloudFolderRow
            label="未识别"
            hint="认不出的影片移到这里，等待人工匹配"
            cid={cloudWs.unrecognized_cid}
            path={cloudWs.unrecognized_path}
            disabled={!effectiveWsAccountId}
            onPick={() => setWsPicker('unrecognized')}
            onClear={() => setWsDraft({ ...cloudWs, unrecognized_cid: null, unrecognized_path: null })}
          />
          <label className="flex cursor-pointer items-center gap-2">
            <input
              type="checkbox"
              checked={cloudWs.move_unrecognized_on_organize}
              onChange={(e) => setWsDraft({ ...cloudWs, move_unrecognized_on_organize: e.target.checked })}
            />
            <span>完整整理时，自动把认不出的文件移入「未识别」</span>
          </label>
        </div>

        <PathPickerModal
          open={wsPicker !== null}
          onClose={() => setWsPicker(null)}
          sourceType="p115"
          accountId={effectiveWsAccountId || undefined}
          initialPath={
            wsPicker === 'pending'
              ? cloudWs.pending_cid || '0'
              : wsPicker === 'library'
                ? cloudWs.library_root_cid || '0'
                : cloudWs.unrecognized_cid || '0'
          }
          forbidRootZero
          title={
            wsPicker === 'pending'
              ? '选择默认待整理目录'
              : wsPicker === 'library'
                ? '选择整理后媒体库根目录'
                : '选择未识别隔离目录'
          }
          confirmLabel="设为默认目录"
          onSelect={(choice) => {
            if (wsPicker === 'pending') {
              setWsDraft({ ...cloudWs, pending_cid: choice.id, pending_path: choice.displayPath })
            } else if (wsPicker === 'library') {
              setWsDraft({
                ...cloudWs,
                library_root_cid: choice.id,
                library_root_path: choice.displayPath,
              })
            } else if (wsPicker === 'unrecognized') {
              setWsDraft({
                ...cloudWs,
                unrecognized_cid: choice.id,
                unrecognized_path: choice.displayPath,
              })
            }
          }}
        />
      </Dialog>

      <Dialog
        open={showSyncPanel}
        onClose={() => setShowSyncPanel(false)}
        title="按分类预设同步媒体库"
        subtitle={`将生成 ${targetPreview.length} 个分库，已有内容的媒体库会保留`}
        width="lg"
        footer={
          <>
            <LinkButton to="/presets" variant="ghost" className="mr-auto">
              <SlidersIcon size={13} />
              <span>换一套预设</span>
            </LinkButton>
            <Button onClick={() => setShowSyncPanel(false)}>取消</Button>
            <Button
              variant="primary"
              disabled={syncMutation.isPending}
              onClick={() => syncMutation.mutate({ root_path: rootPath, delivery_mode: deliveryMode })}
            >
              {syncMutation.isPending ? '正在同步…' : '开始同步'}
            </Button>
          </>
        }
      >
        <div className="space-y-4">
          <div className="flex flex-wrap gap-1.5">
            {targetPreview.map((item) => (
              <span
                key={item.rootPath}
                title={item.rootPath}
                className="rounded-lg px-2.5 py-1 text-[11px] font-medium"
                style={{ backgroundColor: 'var(--mrd-bg-subtle)' }}
              >
                {item.name}
              </span>
            ))}
          </div>
          <DeliveryModeCards value={deliveryMode} onChange={setDeliveryMode} />
          <div>
            <label htmlFor="sync-root" className="mb-1 block text-xs font-medium">
              本地根路径
            </label>
            <div className="flex gap-2">
              <input
                id="sync-root"
                type="text"
                value={rootPath}
                onChange={(e) => setRootPath(e.target.value)}
                className="mrd-input flex-1 font-mono text-xs"
              />
              <Button onClick={() => setPickSyncRoot(true)}>
                <FolderIcon size={13} />
                <span>浏览</span>
              </Button>
            </div>
          </div>
          {syncError && (
            <p role="alert" className="text-xs" style={{ color: 'var(--mrd-danger)' }}>
              {syncError}
            </p>
          )}
        </div>

        <PathPickerModal
          open={pickSyncRoot}
          onClose={() => setPickSyncRoot(false)}
          sourceType="local"
          initialPath={rootPath}
          title="选择同步媒体库根路径"
          confirmLabel="设为媒体库根目录"
          onSelect={(choice) => setRootPath(choice.path)}
        />
      </Dialog>

      <Dialog
        open={editingLib !== null}
        onClose={() => setEditingLib(null)}
        title={`${editingLib?.name ?? ''} 的专属目录`}
        subtitle="留空的网盘目录沿用默认目录"
        footer={
          <>
            <Button onClick={() => setEditingLib(null)}>取消</Button>
            <Button variant="primary" disabled={updateLibMutation.isPending} onClick={saveLibraryDirs}>
              {updateLibMutation.isPending ? '保存中…' : '保存'}
            </Button>
          </>
        }
      >
        <div className="space-y-4">
          <div>
            <label className="mb-1 block text-xs font-medium">本地对应目录</label>
            <div className="flex gap-1.5">
              <input
                type="text"
                value={editRootPath}
                onChange={(e) => setEditRootPath(e.target.value)}
                className="mrd-input flex-1 font-mono"
              />
              <Button
                onClick={() => setLibPicker('root_path')}
              >
                <FolderIcon size={13} />
                <span>浏览</span>
              </Button>
            </div>
          </div>

          {accounts.length > 0 && (
            <div className="grid gap-3 sm:grid-cols-2">
              <div>
                <label className="mb-1 block text-xs font-medium">归属网盘账号</label>
                <GlassSelect
                  ariaLabel="归属网盘账号"
                  value={editAccountId}
                  onChange={(v) => {
                    if (crossesDrives(editAccountId, v)) {
                      setEditPendingCid('')
                      setEditPendingPath('')
                      setEditTargetCid('')
                      setEditTargetPath('')
                    }
                    setEditAccountId(v)
                  }}
                  options={accounts.map((a) => ({
                    value: a.id,
                    label: a.display_name,
                  }))}
                />
              </div>
              <div>
                <label className="mb-1 block text-xs font-medium">整理方式</label>
                <GlassSelect
                  ariaLabel="整理方式"
                  value={editCloudAction}
                  onChange={setEditCloudAction}
                  options={[
                    { value: 'move_and_rename', label: '网盘自动整理', description: '网盘内移动归档并重命名' },
                    { value: 'in_place_keep', label: '网盘文件不动', description: '只生成整理好的 STRM，不移动、不改名网盘文件' },
                    { value: 'hardlink', label: '本地硬链接', description: '本地同盘零额外占用' },
                    { value: 'copy', label: '本地拷贝', description: '跨硬盘整理' },
                  ]}
                />
              </div>
            </div>
          )}

          <div className="grid gap-3 sm:grid-cols-2">
            <div>
              <label className="mb-1 block text-xs font-medium">专属待整理目录</label>
              <div className="flex items-center gap-1.5">
                <button
                  type="button"
                  disabled={!editAccountId}
                  onClick={() => setLibPicker('pending_cid')}
                  title={editPendingCid ? `目录 ID: ${editPendingCid}` : '点击从网盘选择子文件夹'}
                  className="mrd-input flex min-w-0 flex-1 cursor-pointer items-center justify-between gap-2 text-left disabled:opacity-45"
                >
                  <span
                    className="truncate"
                    style={{
                      color: editPendingCid ? 'var(--mrd-text-primary)' : 'var(--mrd-text-tertiary)',
                    }}
                  >
                    {editPendingCid ? editPendingPath || '已选网盘文件夹' : '留空继承全局待整理目录'}
                  </span>
                  <CloudIcon size={13} className="shrink-0 opacity-70" />
                </button>
                {editPendingCid && (
                  <Button
                    onClick={() => {
                      setEditPendingCid('')
                      setEditPendingPath('')
                    }}
                    aria-label="清空专属待整理目录"
                    title="恢复继承全局默认目录"
                  >
                    <XIcon size={13} />
                  </Button>
                )}
              </div>
            </div>

            <div>
              <label className="mb-1 block text-xs font-medium">专属目标目录</label>
              <div className="flex items-center gap-1.5">
                <button
                  type="button"
                  disabled={!editAccountId}
                  onClick={() => setLibPicker('target_root_cid')}
                  title={editTargetCid ? `目录 ID: ${editTargetCid}` : '点击从网盘选择子文件夹'}
                  className="mrd-input flex min-w-0 flex-1 cursor-pointer items-center justify-between gap-2 text-left disabled:opacity-45"
                >
                  <span
                    className="truncate"
                    style={{
                      color: editTargetCid ? 'var(--mrd-text-primary)' : 'var(--mrd-text-tertiary)',
                    }}
                  >
                    {editTargetCid ? editTargetPath || '已选网盘文件夹' : '留空继承全局媒体库目录'}
                  </span>
                  <CloudIcon size={13} className="shrink-0 opacity-70" />
                </button>
                {editTargetCid && (
                  <Button
                    onClick={() => {
                      setEditTargetCid('')
                      setEditTargetPath('')
                    }}
                    aria-label="清空专属目标目录"
                    title="恢复继承全局默认目录"
                  >
                    <XIcon size={13} />
                  </Button>
                )}
              </div>
            </div>
          </div>

          {editError && (
            <p className="text-xs font-medium" style={{ color: 'var(--mrd-danger)' }}>
              {editError}
            </p>
          )}
        </div>

        <PathPickerModal
          open={libPicker !== null}
          onClose={() => setLibPicker(null)}
          sourceType={libPicker === 'root_path' ? 'local' : 'p115'}
          accountId={libPicker === 'root_path' ? undefined : editAccountId}
          initialPath={
            libPicker === 'root_path'
              ? editRootPath
              : libPicker === 'pending_cid'
                ? editPendingCid || '0'
                : editTargetCid || '0'
          }
          title={
            libPicker === 'root_path'
              ? '选择媒体库本地目录'
              : libPicker === 'pending_cid'
                ? '选择专属待整理文件夹'
                : '选择专属目标文件夹'
          }
          forbidRootZero={libPicker !== 'root_path'}
          confirmLabel="选用此目录"
          onSelect={(choice) => {
            if (libPicker === 'root_path') setEditRootPath(choice.path)
            else if (libPicker === 'pending_cid') {
              setEditPendingCid(choice.id)
              setEditPendingPath(choice.displayPath)
            } else if (libPicker === 'target_root_cid') {
              setEditTargetCid(choice.id)
              setEditTargetPath(choice.displayPath)
            }
          }}
        />
      </Dialog>

      <Dialog
        open={scanOpen}
        onClose={() => setScanOpen(false)}
        title="扫描入库"
        width={dryRunReport ? 'xl' : 'lg'}
        footer={
          <>
            <Button onClick={() => setScanOpen(false)}>关闭</Button>
            <Button variant="primary" disabled={scanMutation.isPending} onClick={runScan}>
              {scanMutation.isPending ? '正在执行…' : scanActionMode === 'dry_run' ? '运行模拟预览' : '开始入库'}
            </Button>
          </>
        }
      >
        <div className="space-y-4">
          <div className="space-y-3">
            <div>
              <label className="mb-1 block text-xs font-medium">扫描来源</label>
              <GlassSelect
                ariaLabel="扫描来源"
                value={scanSourceMode}
                onChange={(v) => setScanSourceMode(v as ScanSourceMode)}
                options={[
                  { value: 'library', label: '按已绑定媒体库扫描' },
                  { value: 'p115_dir', label: '网盘指定目录' },
                  { value: 'p115_life_events', label: '115 生活事件增量捕获' },
                  { value: 'local_dir', label: '本地挂载目录' },
                ]}
              />
            </div>

            <div>
              <label className="mb-1.5 block text-xs font-medium">执行模式</label>
              <div className="grid gap-2 sm:grid-cols-2">
                {(
                  [
                    {
                      mode: 'dry_run',
                      title: '模拟预览',
                      desc: '只识别对照，不改网盘、不写数据库',
                    },
                    {
                      mode: 'organize',
                      title: '正式入库',
                      desc: '按各媒体库的整理方式处理文件',
                    },
                  ] as const
                ).map((opt) => {
                  const selected = scanActionMode === opt.mode
                  return (
                    <button
                      key={opt.mode}
                      type="button"
                      onClick={() => setScanActionMode(opt.mode)}
                      className="cursor-pointer rounded-2xl border p-3 text-left transition-colors"
                      style={{
                        backgroundColor: selected ? 'var(--mrd-accent-soft)' : 'var(--mrd-bg-subtle)',
                        borderColor: selected ? 'var(--mrd-accent)' : 'var(--mrd-border-subtle)',
                      }}
                    >
                      <div className="flex items-center justify-between gap-1.5">
                        <span
                          className="text-xs font-semibold"
                          style={{ color: selected ? 'var(--mrd-accent)' : 'var(--mrd-text-primary)' }}
                        >
                          {opt.title}
                        </span>
                        {selected && <CheckIcon size={13} style={{ color: 'var(--mrd-accent)' }} />}
                      </div>
                      <p className="mt-1 text-[11px] leading-snug" style={{ color: 'var(--mrd-text-tertiary)' }}>
                        {opt.desc}
                      </p>
                    </button>
                  )
                })}
              </div>
            </div>
          </div>

          {scanSourceMode === 'library' && (
            <div>
              <label className="mb-1 block text-xs font-medium">目标媒体库</label>
              <GlassSelect
                ariaLabel="目标媒体库"
                value={scanLibraryId}
                onChange={setScanLibraryId}
                options={libraries.map((l) => ({ value: l.id, label: l.name, description: l.root_path }))}
              />
            </div>
          )}

          {(scanSourceMode === 'p115_dir' || scanSourceMode === 'p115_life_events') && (
            <div className="grid gap-3 sm:grid-cols-2">
              <div>
                <label className="mb-1 block text-xs font-medium">网盘账号</label>
                <GlassSelect
                  ariaLabel="网盘账号"
                  value={scanAccountId}
                  onChange={(v) => {
                    // Folder ids belong to one drive.
                    if (crossesDrives(scanAccountId, v)) {
                      setScanRemoteCid('')
                      setScanRemotePath('')
                    }
                    setScanAccountId(v)
                  }}
                  options={accounts.map((a) => ({
                    value: a.id,
                    label: a.display_name,
                  }))}
                />
              </div>
              <div>
                <label className="mb-1 block text-xs font-medium">
                  {scanSourceMode === 'p115_life_events' ? '兜底扫描目录' : '扫描目录'}
                </label>
                <div className="flex items-center gap-1.5">
                  <button
                    type="button"
                    disabled={!scanAccountId}
                    onClick={() => setScanPicker('p115')}
                    title={scanRemoteCid ? `目录 ID: ${scanRemoteCid}` : '点击从网盘选择要扫描的子目录'}
                    className="mrd-input flex min-w-0 flex-1 cursor-pointer items-center justify-between gap-2 text-left disabled:opacity-45"
                  >
                    <span
                      className="truncate font-medium"
                      style={{
                        color: scanRemoteCid ? 'var(--mrd-text-primary)' : 'var(--mrd-text-tertiary)',
                      }}
                    >
                      {scanRemoteCid
                        ? scanRemotePath || '已选网盘文件夹'
                        : scanWs?.pending_path
                          ? `默认：${scanWs.pending_path}`
                          : '点击选择子文件夹…'}
                    </span>
                    <CloudIcon size={13} className="shrink-0 opacity-70" />
                  </button>
                  {scanRemoteCid && (
                    <Button
                      onClick={() => {
                        setScanRemoteCid('')
                        setScanRemotePath('')
                      }}
                      aria-label="清空已选扫描目录"
                      title="清除选择"
                    >
                      <XIcon size={13} />
                    </Button>
                  )}
                </div>
              </div>
            </div>
          )}

          {scanSourceMode === 'local_dir' && (
            <div>
              <label className="mb-1 block text-xs font-medium">本地目录路径</label>
              <div className="flex gap-1.5">
                <input
                  type="text"
                  value={scanLocalDir}
                  onChange={(e) => setScanLocalDir(e.target.value)}
                  placeholder="/media 或容器挂载子目录"
                  className="mrd-input flex-1 font-mono"
                />
                <Button
                  onClick={() => setScanPicker('local')}
                >
                  <FolderIcon size={13} />
                  <span>浏览</span>
                </Button>
              </div>
            </div>
          )}

          {scanActionMode !== 'dry_run' && (
            <label className="flex cursor-pointer items-center gap-2 text-xs">
              <input
                type="checkbox"
                checked={scanRunProbe}
                onChange={(e) => setScanRunProbe(e.target.checked)}
              />
              <span>整批入库完成后统一运行防风控媒体探测（读取精确音视频轨与时长）</span>
            </label>
          )}

          {scanError && (
            <p className="text-xs font-medium" style={{ color: 'var(--mrd-danger)' }}>
              {scanError}
            </p>
          )}

          {dryRunReport && (
            <div
              className="space-y-2.5 rounded-2xl p-3.5 text-xs"
              style={{ backgroundColor: 'var(--mrd-bg-subtle)' }}
            >
              <div className="flex flex-wrap items-center justify-between gap-2 font-semibold">
                <span>
                  模拟完成：共发现 {dryRunReport.discovered} 项 · 命中 {dryRunReport.indexed} · 待人工{' '}
                  {dryRunReport.needs_manual_fix} · 跳过 {dryRunReport.skipped}
                </span>
                {dryRunReport.discovered > 0 && scanActionMode === 'dry_run' && (
                  <Button variant="tonal" size="sm" onClick={() => setScanActionMode('organize')}>
                    切换到「正式入库」
                  </Button>
                )}
              </div>
              {dryRunReport.notices.map((n, i) => (
                <p key={i} className="text-[11px]" style={{ color: 'var(--mrd-text-secondary)' }}>
                  • {n}
                </p>
              ))}
              <OrganizeAuditTable
                rows={dryRunReport.items.slice(0, 100).map(outcomeToAuditRow)}
                emptyMessage="当前扫描范围未发现可预览的媒体文件。"
              />
            </div>
          )}
        </div>

        <PathPickerModal
          open={scanPicker !== null}
          onClose={() => setScanPicker(null)}
          sourceType={scanPicker === 'local' ? 'local' : 'p115'}
          accountId={scanPicker === 'local' ? undefined : scanAccountId}
          initialPath={scanPicker === 'local' ? scanLocalDir : scanRemoteCid || '0'}
          forbidRootZero={scanPicker === 'p115'}
          title={scanPicker === 'local' ? '选择本地扫描目录' : '选择扫描目录'}
          confirmLabel="选择此目录"
          onSelect={(choice) => {
            if (scanPicker === 'local') setScanLocalDir(choice.path)
            else {
              setScanRemoteCid(choice.id)
              setScanRemotePath(choice.displayPath)
            }
          }}
        />
      </Dialog>
    </AppShell>
  )
}

function CloudFolderRow({
  label,
  hint,
  cid,
  path,
  disabled,
  onPick,
  onClear,
}: {
  label: string
  hint: string
  cid: string | null
  path: string | null
  disabled: boolean
  onPick: () => void
  onClear: () => void
}) {
  return (
    <div>
      <p className="mb-1 flex items-baseline gap-2">
        <span className="shrink-0 font-medium">{label}</span>
        <span className="truncate text-[11px]" style={{ color: 'var(--mrd-text-tertiary)' }}>
          {hint}
        </span>
      </p>
      <div className="flex gap-2">
        <button
          type="button"
          disabled={disabled}
          onClick={onPick}
          title={path ?? undefined}
          aria-label={`选择${label}目录`}
          className="mrd-input flex min-w-0 flex-1 cursor-pointer items-center gap-2 text-left disabled:cursor-not-allowed disabled:opacity-50"
        >
          <CloudIcon size={14} className="shrink-0 opacity-60" />
          <span className="truncate" style={cid ? undefined : { color: 'var(--mrd-text-tertiary)' }}>
            {path ?? (cid ? '已选网盘文件夹' : '选择目录')}
          </span>
        </button>
        {cid && <Button onClick={onClear}>清空</Button>}
      </div>
    </div>
  )
}
