import { useRef, useState, type DragEvent } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { AnimatePresence } from 'motion/react'
import { Button } from './Button'
import { Dialog } from './Dialog'
import { ArrowDownIcon, ArrowUpIcon, CheckCircleIcon, KeyIcon, ShieldCheckIcon } from './Icons'
import { Segmented } from './Segmented'
import { Switch } from './Switch'
import { errorText } from '../lib/format'
import {
  exportConfigBackup,
  fetchBackupSummary,
  importConfigBackup,
  previewConfigBackup,
  type BackupCategory,
  type BackupCounts,
  type BackupImportMode,
  type BackupImportReport,
  type BackupPreviewResponse,
} from '../lib/api'

const CATEGORY_META: { id: BackupCategory; label: string; desc: string; countOf: (c: BackupCounts) => number }[] = [
  {
    id: 'system_settings',
    label: '系统与目录设置',
    desc: '目录路径、115 工作区、名称、转码、代理、TMDb/AI',
    countOf: (c) => c.system_settings,
  },
  {
    id: 'storage_accounts',
    label: '存储与网盘账号',
    desc: '115 与插件网盘账号信息及工作目录',
    countOf: (c) => c.storage_accounts,
  },
  {
    id: 'libraries',
    label: '媒体库配置',
    desc: '各媒体库路径、交付方式与绑定账号',
    countOf: (c) => c.libraries,
  },
  {
    id: 'presets_and_rules',
    label: '预设与识别规则',
    desc: '命名/分类/洗版预设与自定义识别规则',
    countOf: (c) => c.presets + c.recognition_rules,
  },
  {
    id: 'plugins',
    label: '插件与市场源',
    desc: '插件仓库源、插件实例配置与持久化状态',
    countOf: (c) => c.plugin_repositories + c.plugin_instances,
  },
  {
    id: 'workflows',
    label: '自动化工作流',
    desc: '系统工作流定制与自建工作流',
    countOf: (c) => c.workflows,
  },
  {
    id: 'subscriptions',
    label: '订阅追更',
    desc: '已订阅的电影、剧集与缺集状态',
    countOf: (c) => c.subscriptions,
  },
]

const BASE_CATEGORIES: BackupCategory[] = ['system_settings', 'libraries', 'presets_and_rules']
const ALL_CATEGORIES: BackupCategory[] = CATEGORY_META.map((c) => c.id)

function categoryLabel(id: BackupCategory) {
  return CATEGORY_META.find((m) => m.id === id)?.label ?? id
}

function formatExportTime(raw: string) {
  const date = new Date(raw)
  if (Number.isNaN(date.getTime())) return raw
  return new Intl.DateTimeFormat('zh-CN', {
    year: 'numeric',
    month: '2-digit',
    day: '2-digit',
    hour: '2-digit',
    minute: '2-digit',
  }).format(date)
}

function downloadJson(data: Record<string, unknown>) {
  const stamp = new Date().toISOString().slice(0, 19).replace(/[:T]/g, '-')
  const blob = new Blob([JSON.stringify(data, null, 2)], { type: 'application/json;charset=utf-8' })
  const url = URL.createObjectURL(blob)
  const a = document.createElement('a')
  a.href = url
  a.download = `meridian-config-${stamp}.json`
  document.body.appendChild(a)
  a.click()
  a.remove()
  URL.revokeObjectURL(url)
}

/** Card on SettingsPage allowing admins to export or import portable Meridian configuration backups. */
export function ConfigBackupCard() {
  const summaryQuery = useQuery({
    queryKey: ['system', 'config-backup', 'summary'],
    queryFn: fetchBackupSummary,
  })
  const [openModal, setOpenModal] = useState<'export' | 'import' | null>(null)
  const counts = summaryQuery.data

  const totalItems = counts
    ? counts.system_settings +
      counts.storage_accounts +
      counts.libraries +
      counts.presets +
      counts.recognition_rules +
      counts.plugin_repositories +
      counts.plugin_instances +
      counts.workflows +
      counts.subscriptions
    : 0

  return (
    <>
      <section className="mrd-surface overflow-hidden rounded-[20px]">
        <header className="flex items-center justify-between gap-3 px-5 pb-2 pt-4">
          <h2 className="text-sm font-semibold">配置备份与恢复</h2>
          <div className="flex items-center gap-3 text-[11px]" style={{ color: 'var(--mrd-text-tertiary)' }}>
            <span className="font-mono">JSON · AES-256-GCM</span>
          </div>
        </header>
        <div className="divide-y divide-[var(--mrd-border-subtle)]">
          <div className="px-5 py-3.5 text-xs leading-relaxed" style={{ color: 'var(--mrd-text-secondary)' }}>
            按分类导出目录、媒体库、凭据库、插件与自动化配置，便于在新环境快速重建。不含账号密码、媒体影片记录、播放进度与日志。
            {counts && (
              <p className="mt-2 flex flex-wrap gap-x-4 gap-y-1 text-[11px]" style={{ color: 'var(--mrd-text-tertiary)' }}>
                <span>共 {totalItems} 项配置</span>
                <span>{counts.libraries} 个媒体库</span>
                <span>{counts.plugin_instances} 个插件实例</span>
                <span>{counts.secrets} 条托管凭据</span>
              </p>
            )}
          </div>
        </div>
        <footer
          className="flex flex-wrap items-center justify-end gap-2 border-t px-5 py-3"
          style={{ borderColor: 'var(--mrd-border-subtle)' }}
        >
          <Button onClick={() => setOpenModal('import')}>
            <ArrowUpIcon size={13} />
            <span>导入配置</span>
          </Button>
          <Button variant="primary" onClick={() => setOpenModal('export')}>
            <ArrowDownIcon size={13} />
            <span>导出配置</span>
          </Button>
        </footer>
      </section>

      <AnimatePresence>
        {openModal === 'export' && (
          <ExportDialog counts={counts} onClose={() => setOpenModal(null)} />
        )}
        {openModal === 'import' && <ImportDialog onClose={() => setOpenModal(null)} />}
      </AnimatePresence>
    </>
  )
}

function ExportDialog({ counts, onClose }: { counts?: BackupCounts; onClose: () => void }) {
  const [selected, setSelected] = useState<Set<BackupCategory>>(() => new Set(ALL_CATEGORIES))
  const [includeSecrets, setIncludeSecrets] = useState(true)
  const [passphrase, setPassphrase] = useState('')
  const [confirmPassphrase, setConfirmPassphrase] = useState('')
  const [error, setError] = useState<string | null>(null)

  const exportMutation = useMutation({
    mutationFn: () =>
      exportConfigBackup({
        categories: [...selected],
        include_secrets: includeSecrets,
        passphrase: passphrase.trim() || null,
      }),
    onSuccess: (data) => {
      downloadJson(data)
      onClose()
    },
    onError: (err) => setError(errorText(err, '导出配置失败')),
  })

  function toggleCategory(id: BackupCategory) {
    setError(null)
    setSelected((prev) => {
      const next = new Set(prev)
      if (next.has(id)) next.delete(id)
      else next.add(id)
      return next
    })
  }

  function submit() {
    setError(null)
    if (selected.size === 0) {
      setError('请至少选择一个要导出的配置分类')
      return
    }
    const pass = passphrase.trim()
    if (pass) {
      if (pass.length < 6) {
        setError('备份加密密码至少需要 6 个字符')
        return
      }
      if (pass !== confirmPassphrase.trim()) {
        setError('两次输入的密码不一致')
        return
      }
    }
    exportMutation.mutate()
  }

  return (
    <Dialog
      onClose={onClose}
      width="lg"
      title="导出 Meridian 配置"
      subtitle="选择需要备份的配置项，生成的 JSON 文件可用于新实例快速恢复。"
      footer={
        <>
          <div className="mr-auto flex items-center gap-1.5">
            <Button size="sm" variant="ghost" onClick={() => setSelected(new Set(ALL_CATEGORIES))}>
              全选
            </Button>
            <Button size="sm" variant="ghost" onClick={() => setSelected(new Set(BASE_CATEGORIES))}>
              仅基础配置
            </Button>
          </div>
          <Button onClick={onClose}>取消</Button>
          <Button variant="primary" disabled={selected.size === 0 || exportMutation.isPending} onClick={submit}>
            <ArrowDownIcon size={13} />
            <span>{exportMutation.isPending ? '生成中…' : '导出并下载'}</span>
          </Button>
        </>
      }
    >
      <div className="space-y-4">
        <div className="grid gap-2.5 sm:grid-cols-2">
          {CATEGORY_META.map((cat) => {
            const checked = selected.has(cat.id)
            const count = counts ? cat.countOf(counts) : null
            return (
              <label
                key={cat.id}
                className="flex cursor-pointer items-start gap-3 rounded-2xl border px-3.5 py-3 transition-colors"
                style={{
                  backgroundColor: checked ? 'var(--mrd-accent-soft)' : 'var(--mrd-bg-subtle)',
                  borderColor: checked ? 'var(--mrd-accent)' : 'var(--mrd-border-subtle)',
                }}
              >
                <input
                  type="checkbox"
                  checked={checked}
                  onChange={() => toggleCategory(cat.id)}
                  className="mt-0.5 h-4 w-4 shrink-0 cursor-pointer accent-[var(--mrd-accent)]"
                />
                <div className="min-w-0 flex-1">
                  <div className="flex items-center justify-between gap-2">
                    <span className="text-xs font-semibold">{cat.label}</span>
                    {count !== null && (
                      <span className="text-[11px] tabular-nums" style={{ color: 'var(--mrd-text-tertiary)' }}>
                        {count} 项
                      </span>
                    )}
                  </div>
                  <p className="mt-0.5 text-[11px] leading-relaxed" style={{ color: 'var(--mrd-text-secondary)' }}>
                    {cat.desc}
                  </p>
                </div>
              </label>
            )
          })}
        </div>

        <div
          className="space-y-3 rounded-2xl border p-4"
          style={{ backgroundColor: 'var(--mrd-bg-subtle)', borderColor: 'var(--mrd-border-subtle)' }}
        >
          <div className="flex items-center justify-between gap-4">
            <div className="flex items-center gap-2">
              <KeyIcon size={14} style={{ color: 'var(--mrd-accent)' }} />
              <span className="text-xs font-semibold">
                包含凭据库{counts ? `（当前共 ${counts.secrets} 条）` : ''}
              </span>
            </div>
            <Switch checked={includeSecrets} onChange={setIncludeSecrets} label="包含凭据库" />
          </div>
          <p className="text-[11px] leading-relaxed" style={{ color: 'var(--mrd-text-secondary)' }}>
            导出时会将关联的 115 Cookie/令牌、TMDb / AI Key、代理密码和插件授权码从当前主密钥解出，方便迁移到主密钥不同的新实例。
          </p>
          <div className="grid gap-2.5 sm:grid-cols-2">
            <input
              type="password"
              autoComplete="new-password"
              value={passphrase}
              onChange={(e) => {
                setError(null)
                setPassphrase(e.target.value)
              }}
              placeholder="备份加密密码（可选，至少 6 位）"
              className="mrd-input mrd-input-sm"
            />
            <input
              type="password"
              autoComplete="new-password"
              value={confirmPassphrase}
              disabled={!passphrase.trim()}
              onChange={(e) => {
                setError(null)
                setConfirmPassphrase(e.target.value)
              }}
              placeholder="确认备份密码"
              className="mrd-input mrd-input-sm disabled:opacity-50"
            />
          </div>
          {includeSecrets && !passphrase.trim() ? (
            <p className="text-[11px]" style={{ color: 'var(--mrd-warning)' }}>
              提示：未设置加密密码时，导出的 JSON 将包含明文凭据，请妥善保管并避免公开分享。
            </p>
          ) : passphrase.trim() ? (
            <p className="inline-flex items-center gap-1.5 text-[11px]" style={{ color: 'var(--mrd-success)' }}>
              <ShieldCheckIcon size={13} />
              <span>将使用 Argon2id + AES-256-GCM 对整份备份加密</span>
            </p>
          ) : null}
        </div>

        {error && (
          <p
            className="rounded-xl px-3 py-2 text-xs font-medium"
            style={{ backgroundColor: 'var(--mrd-danger-soft)', color: 'var(--mrd-danger)' }}
          >
            {error}
          </p>
        )}
      </div>
    </Dialog>
  )
}

function ImportDialog({ onClose }: { onClose: () => void }) {
  const queryClient = useQueryClient()
  const inputRef = useRef<HTMLInputElement | null>(null)
  const [dragging, setDragging] = useState(false)
  const [fileName, setFileName] = useState<string | null>(null)
  const [rawBackup, setRawBackup] = useState<Record<string, unknown> | null>(null)
  const [passphrase, setPassphrase] = useState('')
  const [preview, setPreview] = useState<BackupPreviewResponse | null>(null)
  const [mode, setMode] = useState<BackupImportMode>('merge')
  const [selected, setSelected] = useState<Set<BackupCategory>>(() => new Set())
  const [includeSecrets, setIncludeSecrets] = useState(true)
  const [installMissing, setInstallMissing] = useState(true)
  const [report, setReport] = useState<BackupImportReport | null>(null)
  const [error, setError] = useState<string | null>(null)

  const previewMutation = useMutation({
    mutationFn: (args: { backup: Record<string, unknown>; pass?: string | null }) =>
      previewConfigBackup({ backup: args.backup, passphrase: args.pass || null }),
    onSuccess: (res) => {
      setError(null)
      setPreview(res)
      if (!res.locked) {
        setSelected(new Set(res.categories.filter((c) => c.backup_count > 0 || c.secret_count > 0).map((c) => c.category)))
        setIncludeSecrets(res.includes_secrets)
      }
    },
    onError: (err) => setError(errorText(err, '解析备份文件失败')),
  })

  const importMutation = useMutation({
    mutationFn: () =>
      importConfigBackup({
        backup: rawBackup ?? {},
        passphrase: passphrase.trim() || null,
        mode,
        categories: [...selected],
        include_secrets: includeSecrets,
        install_missing_plugins: installMissing,
      }),
    onSuccess: async (res) => {
      setError(null)
      setReport(res)
      await queryClient.invalidateQueries()
    },
    onError: (err) => setError(errorText(err, '导入配置失败')),
  })

  async function loadFile(file: File) {
    setError(null)
    setReport(null)
    setPreview(null)
    setPassphrase('')
    try {
      const text = await file.text()
      const parsed: unknown = JSON.parse(text)
      if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) {
        setError('备份文件不是有效的 JSON 对象')
        return
      }
      const obj = parsed as Record<string, unknown>
      setFileName(file.name)
      setRawBackup(obj)
      previewMutation.mutate({ backup: obj })
    } catch {
      setError('无法解析 JSON 文件，请确认选择的是 Meridian 导出的备份')
    }
  }

  function onDrop(e: DragEvent<HTMLDivElement>) {
    e.preventDefault()
    setDragging(false)
    const file = e.dataTransfer.files?.[0]
    if (file) void loadFile(file)
  }

  function toggleCategory(id: BackupCategory) {
    setSelected((prev) => {
      const next = new Set(prev)
      if (next.has(id)) next.delete(id)
      else next.add(id)
      return next
    })
  }

  const readyToImport = preview !== null && !preview.locked && report === null

  return (
    <Dialog
      onClose={onClose}
      width="lg"
      title={report ? '导入完成' : '导入 Meridian 配置'}
      subtitle={
        report
          ? '所选配置已应用到当前实例，相关页面数据已刷新。'
          : '上传此前导出的 JSON 备份，预览差异后选择增量合并或覆盖导入。'
      }
      footer={
        report ? (
          <Button variant="primary" onClick={onClose}>
            完成
          </Button>
        ) : (
          <>
            {rawBackup && (
              <Button
                variant="ghost"
                className="mr-auto"
                onClick={() => {
                  setRawBackup(null)
                  setFileName(null)
                  setPreview(null)
                  setPassphrase('')
                  setError(null)
                }}
              >
                重新选择文件
              </Button>
            )}
            <Button onClick={onClose}>取消</Button>
            {readyToImport && (
              <Button
                variant="primary"
                disabled={selected.size === 0 || importMutation.isPending}
                onClick={() => importMutation.mutate()}
              >
                {importMutation.isPending ? '导入中…' : mode === 'overwrite' ? '确认覆盖导入' : '确认增量导入'}
              </Button>
            )}
          </>
        )
      }
    >
      <input
        ref={inputRef}
        type="file"
        accept="application/json,.json"
        className="hidden"
        onChange={(e) => {
          const file = e.target.files?.[0]
          if (file) void loadFile(file)
          e.target.value = ''
        }}
      />

      {report ? (
        <div className="space-y-4">
          <div
            className="flex items-start gap-3 rounded-2xl p-4"
            style={{ backgroundColor: 'var(--mrd-bg-subtle)' }}
          >
            <CheckCircleIcon size={20} className="mt-0.5 shrink-0" style={{ color: 'var(--mrd-success)' }} />
            <div className="space-y-1.5 text-xs">
              <p className="font-semibold">配置已成功恢复</p>
              <p className="tabular-nums" style={{ color: 'var(--mrd-text-secondary)' }}>
                新增 {report.inserted} 项 · 更新 {report.updated} 项 · 跳过 {report.skipped} 项
                {report.secrets_restored > 0 ? ` · 恢复凭据 ${report.secrets_restored} 条` : ''}
              </p>
              {report.plugins_installed.length > 0 && (
                <p style={{ color: 'var(--mrd-text-secondary)' }}>
                  自动安装插件：{report.plugins_installed.join('、')}
                </p>
              )}
            </div>
          </div>
          {report.warnings.length > 0 && (
            <div
              className="space-y-1.5 rounded-2xl border p-4 text-xs"
              style={{ borderColor: 'var(--mrd-border-subtle)', backgroundColor: 'var(--mrd-bg-subtle)' }}
            >
              <p className="font-semibold" style={{ color: 'var(--mrd-warning)' }}>
                注意事项（{report.warnings.length}）
              </p>
              <ul className="list-disc space-y-1 pl-4" style={{ color: 'var(--mrd-text-secondary)' }}>
                {report.warnings.map((w, i) => (
                  <li key={`${w}-${i}`}>{w}</li>
                ))}
              </ul>
            </div>
          )}
        </div>
      ) : !rawBackup ? (
        <div className="space-y-3">
          <div
            role="button"
            tabIndex={0}
            onClick={() => inputRef.current?.click()}
            onKeyDown={(e) => {
              if (e.key === 'Enter' || e.key === ' ') inputRef.current?.click()
            }}
            onDragOver={(e) => {
              e.preventDefault()
              setDragging(true)
            }}
            onDragLeave={() => setDragging(false)}
            onDrop={onDrop}
            className="flex cursor-pointer flex-col items-center justify-center gap-2 rounded-2xl border border-dashed px-6 py-12 text-center transition-colors"
            style={{
              backgroundColor: dragging ? 'var(--mrd-accent-soft)' : 'var(--mrd-bg-subtle)',
              borderColor: dragging ? 'var(--mrd-accent)' : 'var(--mrd-border-strong)',
            }}
          >
            <ArrowUpIcon size={24} style={{ color: 'var(--mrd-accent)' }} />
            <p className="text-xs font-semibold">点击选择或拖拽 JSON 备份文件到这里</p>
            <p className="text-[11px]" style={{ color: 'var(--mrd-text-tertiary)' }}>
              最大支持 16 MB · 支持明文或密码加密的 Meridian 配置备份
            </p>
          </div>
          {error && (
            <p
              className="rounded-xl px-3 py-2 text-xs font-medium"
              style={{ backgroundColor: 'var(--mrd-danger-soft)', color: 'var(--mrd-danger)' }}
            >
              {error}
            </p>
          )}
        </div>
      ) : previewMutation.isPending ? (
        <div className="space-y-2 py-4">
          <div className="h-14 animate-pulse rounded-2xl" style={{ backgroundColor: 'var(--mrd-bg-subtle)' }} />
          <div className="h-24 animate-pulse rounded-2xl" style={{ backgroundColor: 'var(--mrd-bg-subtle)' }} />
        </div>
      ) : preview?.locked ? (
        <div className="space-y-4">
          <div className="rounded-2xl p-4 text-xs" style={{ backgroundColor: 'var(--mrd-bg-subtle)' }}>
            <p className="font-semibold">{fileName}</p>
            <p className="mt-1" style={{ color: 'var(--mrd-text-secondary)' }}>
              来自 Meridian v{preview.meridian_version} · {formatExportTime(preview.exported_at)} · 已加密
            </p>
          </div>
          <div className="flex gap-2">
            <input
              type="password"
              value={passphrase}
              onChange={(e) => {
                setError(null)
                setPassphrase(e.target.value)
              }}
              onKeyDown={(e) => {
                if (e.key === 'Enter' && passphrase.trim()) {
                  previewMutation.mutate({ backup: rawBackup, pass: passphrase.trim() })
                }
              }}
              placeholder="输入备份加密密码解锁预览"
              className="mrd-input mrd-input-sm flex-1"
            />
            <Button
              variant="primary"
              disabled={!passphrase.trim() || previewMutation.isPending}
              onClick={() => previewMutation.mutate({ backup: rawBackup, pass: passphrase.trim() })}
            >
              解锁
            </Button>
          </div>
          {error && (
            <p
              className="rounded-xl px-3 py-2 text-xs font-medium"
              style={{ backgroundColor: 'var(--mrd-danger-soft)', color: 'var(--mrd-danger)' }}
            >
              {error}
            </p>
          )}
        </div>
      ) : preview ? (
        <div className="space-y-4">
          <div
            className="flex flex-wrap items-center justify-between gap-3 rounded-2xl px-4 py-3 text-xs"
            style={{ backgroundColor: 'var(--mrd-bg-subtle)' }}
          >
            <div className="min-w-0">
              <p className="truncate font-semibold">{fileName}</p>
              <p className="mt-0.5 text-[11px]" style={{ color: 'var(--mrd-text-secondary)' }}>
                来源 Meridian v{preview.meridian_version} · {formatExportTime(preview.exported_at)}
                {preview.encrypted ? ' · 已解密' : ''}
              </p>
            </div>
            <Segmented
              label="导入方式"
              size="sm"
              value={mode}
              onChange={setMode}
              options={[
                { value: 'merge', label: '增量合并' },
                { value: 'overwrite', label: '覆盖导入' },
              ]}
            />
          </div>

          <p className="text-[11px] leading-relaxed" style={{ color: 'var(--mrd-text-tertiary)' }}>
            {mode === 'merge'
              ? '增量合并：只补充本机缺失的条目，保留已有配置不变（不会删除任何媒体库或影片）。'
              : '覆盖导入：对已勾选分类中同名的条目用备份内容覆盖更新；未勾选分类及现有影片记录不受影响。'}
          </p>

          <div className="space-y-1.5">
            {preview.categories.map((cat) => {
              const checked = selected.has(cat.category)
              return (
                <label
                  key={cat.category}
                  className="flex cursor-pointer items-center gap-3 rounded-2xl border px-3.5 py-2.5 text-xs transition-colors"
                  style={{
                    backgroundColor: checked ? 'var(--mrd-accent-soft)' : 'var(--mrd-bg-subtle)',
                    borderColor: checked ? 'var(--mrd-accent)' : 'var(--mrd-border-subtle)',
                  }}
                >
                  <input
                    type="checkbox"
                    checked={checked}
                    onChange={() => toggleCategory(cat.category)}
                    className="h-4 w-4 shrink-0 cursor-pointer accent-[var(--mrd-accent)]"
                  />
                  <span className="font-semibold">{categoryLabel(cat.category)}</span>
                  <span className="ml-auto flex flex-wrap items-center gap-2 text-[11px] tabular-nums" style={{ color: 'var(--mrd-text-secondary)' }}>
                    <span>备份 {cat.backup_count} 项</span>
                    <span>本机 {cat.existing_count} 项</span>
                    {cat.conflict_count > 0 && (
                      <span style={{ color: mode === 'overwrite' ? 'var(--mrd-warning)' : 'var(--mrd-text-tertiary)' }}>
                        重名 {cat.conflict_count}
                      </span>
                    )}
                    {cat.secret_count > 0 && (
                      <span style={{ color: 'var(--mrd-accent)' }}>含凭据 {cat.secret_count}</span>
                    )}
                  </span>
                </label>
              )
            })}
          </div>

          {preview.includes_secrets && (
            <div
              className="flex items-center justify-between gap-4 rounded-2xl border px-4 py-3"
              style={{ backgroundColor: 'var(--mrd-bg-subtle)', borderColor: 'var(--mrd-border-subtle)' }}
            >
              <div>
                <p className="text-xs font-semibold">恢复备份中的凭据（{preview.secret_count} 条）</p>
                <p className="mt-0.5 text-[11px]" style={{ color: 'var(--mrd-text-secondary)' }}>
                  导入后会使用当前实例的主密钥重新加密存入凭据库。
                </p>
              </div>
              <Switch checked={includeSecrets} onChange={setIncludeSecrets} label="恢复凭据" />
            </div>
          )}

          {preview.missing_plugins.length > 0 && (
            <div
              className="space-y-2 rounded-2xl border px-4 py-3"
              style={{ backgroundColor: 'var(--mrd-bg-subtle)', borderColor: 'var(--mrd-border-subtle)' }}
            >
              <div className="flex items-center justify-between gap-4">
                <div>
                  <p className="text-xs font-semibold">自动从插件市场安装缺失插件（{preview.missing_plugins.length} 个）</p>
                  <p className="mt-0.5 text-[11px]" style={{ color: 'var(--mrd-text-secondary)' }}>
                    缺失：{preview.missing_plugins.map((p) => p.display_name).join('、')}
                  </p>
                </div>
                <Switch checked={installMissing} onChange={setInstallMissing} label="自动安装缺失插件" />
              </div>
            </div>
          )}

          {error && (
            <p
              className="rounded-xl px-3 py-2 text-xs font-medium"
              style={{ backgroundColor: 'var(--mrd-danger-soft)', color: 'var(--mrd-danger)' }}
            >
              {error}
            </p>
          )}
        </div>
      ) : error ? (
        <p
          className="rounded-xl px-3 py-2 text-xs font-medium"
          style={{ backgroundColor: 'var(--mrd-danger-soft)', color: 'var(--mrd-danger)' }}
        >
          {error}
        </p>
      ) : null}
    </Dialog>
  )
}
