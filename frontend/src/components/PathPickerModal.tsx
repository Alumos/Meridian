import { useEffect, useState, type ReactNode } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Button } from './Button'
import {
  ApiClientError,
  fetchFsSources,
  listFs,
  mkdirFs,
  type FsSourceType,
} from '../lib/api'
import { FsBreadcrumbs } from './FsBreadcrumbs'
import { Dialog } from './Dialog'
import { errorText } from '../lib/format'
import {
  ArrowUpIcon,
  ChevronRightIcon,
  FolderIcon,
  FolderPlusIcon,
  HardDriveIcon,
} from './Icons'

export interface PathPickerSelection {
  path: string
  id: string
  name: string
  displayPath: string
}

export function PathPickerModal({
  open,
  onClose,
  sourceType,
  accountId,
  initialPath,
  title,
  description,
  forbidRootZero = false,
  confirmLabel = '选择当前目录',
  extra,
  onSelect,
}: {
  open: boolean
  onClose: () => void
  sourceType: FsSourceType
  accountId?: string
  initialPath?: string
  title: string
  description?: string
  forbidRootZero?: boolean
  confirmLabel?: string
  /** Controls above the folder navigation. */
  extra?: ReactNode
  onSelect: (choice: PathPickerSelection) => void
}) {
  const queryClient = useQueryClient()
  const [currentPath, setCurrentPath] = useState<string | undefined>(initialPath)
  const [page, setPage] = useState(1)
  const [creatingFolder, setCreatingFolder] = useState(false)
  const [newFolderName, setNewFolderName] = useState('')
  const [mkdirError, setMkdirError] = useState<string | null>(null)

  useEffect(() => {
    if (open) {
      setCurrentPath(initialPath || (sourceType === 'p115' ? '0' : undefined))
      setPage(1)
      setCreatingFolder(false)
      setNewFolderName('')
      setMkdirError(null)
    }
  }, [open, initialPath, sourceType])

  const sourcesQuery = useQuery({
    queryKey: ['fs', 'sources'],
    queryFn: fetchFsSources,
    enabled: open && sourceType === 'local',
  })

  const listQuery = useQuery({
    queryKey: ['fs', 'picker', sourceType, accountId ?? '', currentPath ?? '', page],
    queryFn: () =>
      listFs({
        source_type: sourceType,
        account_id: accountId,
        path: currentPath,
        page,
        page_size: 50,
        dirs_only: true,
      }),
    enabled: open && (sourceType === 'local' || Boolean(accountId)),
  })

  const mkdirMutation = useMutation({
    mutationFn: mkdirFs,
    onSuccess: async (created) => {
      setMkdirError(null)
      setCreatingFolder(false)
      setNewFolderName('')
      setCurrentPath(created.path)
      setPage(1)
      await queryClient.invalidateQueries({ queryKey: ['fs'] })
    },
    onError: (err) => {
      setMkdirError(errorText(err, '新建文件夹失败'))
    },
  })

  const pageData = listQuery.data
  const activePath = pageData?.current_path ?? currentPath ?? (sourceType === 'p115' ? '0' : '')
  const totalPages = pageData ? Math.max(1, Math.ceil(pageData.total / pageData.page_size)) : 1
  const blockedByRootZero = sourceType === 'p115' && forbidRootZero && activePath === '0'
  const breadcrumbs = pageData?.breadcrumbs ?? []
  const currentName = breadcrumbs[breadcrumbs.length - 1]?.name ?? activePath
  const currentDirDisplay =
    breadcrumbs.length > 0 ? breadcrumbs.map((b) => b.name).join(' / ') : activePath || '—'

  function handleCreateFolder() {
    const clean = newFolderName.trim()
    if (!clean) {
      setMkdirError('请输入新文件夹名称')
      return
    }
    if (!activePath) return
    mkdirMutation.mutate({
      source_type: sourceType,
      account_id: accountId,
      parent_path: activePath,
      name: clean,
    })
  }

  return (
    <Dialog
      open={open}
      onClose={onClose}
      title={title}
      subtitle={description}
      width="lg"
      toolbar={
        <div className="space-y-2.5">
        {extra}
        {sourceType === 'local' && (sourcesQuery.data?.local_roots ?? []).length > 0 && (
          <div className="flex flex-wrap gap-1.5">
            {(sourcesQuery.data?.local_roots ?? []).map((root) => {
              const selected = activePath.startsWith(root.path)
              return (
                <button
                  key={root.id}
                  type="button"
                  disabled={!root.exists}
                  onClick={() => {
                    setCurrentPath(root.path)
                    setPage(1)
                  }}
                  className="inline-flex cursor-pointer items-center gap-1.5 rounded-lg px-2.5 py-1 text-[11px] font-medium disabled:cursor-not-allowed disabled:opacity-45"
                  style={{
                    backgroundColor: selected ? 'var(--mrd-accent-soft)' : 'var(--mrd-bg-subtle)',
                    color: selected ? 'var(--mrd-accent)' : 'var(--mrd-text-secondary)',
                  }}
                >
                  <HardDriveIcon size={13} />
                  <span>{root.label}</span>
                  <span className="font-mono text-[10px] opacity-75">{root.path}</span>
                </button>
              )
            })}
          </div>
        )}

        <div className="flex flex-wrap items-center justify-between gap-2">
          <div className="flex min-w-0 flex-1 items-center gap-1 overflow-x-auto text-xs">
            <Button
              size="sm"
              disabled={!pageData?.parent_path}
              onClick={() => {
                if (pageData?.parent_path) {
                  setCurrentPath(pageData.parent_path)
                  setPage(1)
                }
              }}
              title="返回上一级"
            >
              <ArrowUpIcon size={13} />
              <span>上级</span>
            </Button>

            <FsBreadcrumbs
              compact
              breadcrumbs={breadcrumbs}
              onSelect={(path) => {
                setCurrentPath(path)
                setPage(1)
              }}
            />
          </div>

          <Button
            size="sm"
            onClick={() => {
              setCreatingFolder(!creatingFolder)
              setMkdirError(null)
            }}
          >
            <FolderPlusIcon size={13} />
            <span>新建文件夹</span>
          </Button>
        </div>

        {creatingFolder && (
          <div className="space-y-2">
            <div className="flex gap-2">
              <input
                type="text"
                value={newFolderName}
                onChange={(e) => setNewFolderName(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === 'Enter') handleCreateFolder()
                }}
                placeholder="输入新文件夹名称…"
                className="mrd-input flex-1"
              />
              <Button variant="primary" disabled={mkdirMutation.isPending} onClick={handleCreateFolder}>
                {mkdirMutation.isPending ? '创建中…' : '确认创建'}
              </Button>
            </div>
            {mkdirError && (
              <p className="text-[11px]" style={{ color: 'var(--mrd-danger)' }}>
                {mkdirError}
              </p>
            )}
          </div>
        )}

        </div>
      }
      footer={
        <>
          {blockedByRootZero && (
            <p
              className="w-full rounded-xl px-3 py-2 text-[11px]"
              style={{ backgroundColor: 'var(--mrd-warning-soft)', color: 'var(--mrd-warning)' }}
            >
              不能直接选中网盘根目录，请进入具体子文件夹后再确认。
            </p>
          )}
          <div className="mr-auto flex min-w-0 items-center gap-2 text-[11px]" style={{ color: 'var(--mrd-text-tertiary)' }}>
            <span className="shrink-0">当前目录：</span>
            <span
              className="truncate rounded px-1.5 py-0.5 font-medium"
              style={{ backgroundColor: 'var(--mrd-bg-subtle)', color: 'var(--mrd-text-primary)' }}
              title={activePath || undefined}
            >
              {currentDirDisplay}
            </span>
            {totalPages > 1 && (
              <span className="ml-2 inline-flex items-center gap-1">
                <Button size="sm" disabled={page <= 1} onClick={() => setPage((p) => Math.max(1, p - 1))}>
                  上一页
                </Button>
                <span>
                  {page}/{totalPages}
                </span>
                <Button
                  size="sm"
                  disabled={page >= totalPages}
                  onClick={() => setPage((p) => Math.min(totalPages, p + 1))}
                >
                  下一页
                </Button>
              </span>
            )}
          </div>
          <Button onClick={onClose}>取消</Button>
          <Button
            variant="primary"
            disabled={!activePath || blockedByRootZero}
            onClick={() => {
              onSelect({ path: activePath, id: activePath, name: currentName, displayPath: currentDirDisplay })
              onClose()
            }}
          >
            {confirmLabel}
          </Button>
        </>
      }
    >
      <div className="min-h-[240px]">
        {sourceType === 'p115' && !accountId ? (
          <p className="py-10 text-center text-xs" style={{ color: 'var(--mrd-text-secondary)' }}>
            尚未指定 115 存储账号，请先在「网盘号池管理」绑定至少一个账号。
          </p>
        ) : listQuery.isLoading ? (
          <p className="py-10 text-center text-xs" style={{ color: 'var(--mrd-text-tertiary)' }}>
            正在读取目录列表…
          </p>
        ) : listQuery.isError ? (
          <p className="py-10 text-center text-xs" style={{ color: 'var(--mrd-danger)' }}>
            {listQuery.error instanceof ApiClientError
              ? listQuery.error.detail
              : '加载目录列表失败'}
          </p>
        ) : (pageData?.items ?? []).length === 0 ? (
          <p className="py-10 text-center text-xs" style={{ color: 'var(--mrd-text-tertiary)' }}>
            当前目录下没有更多子文件夹，可直接确认使用此目录或新建子文件夹。
          </p>
        ) : (
          <div className="space-y-1">
            {(pageData?.items ?? []).map((entry) => (
              <button
                key={entry.id}
                type="button"
                onClick={() => {
                  setCurrentPath(entry.path)
                  setPage(1)
                }}
                className="flex w-full cursor-pointer items-center justify-between rounded-xl px-3 py-2 text-left text-xs transition-colors hover:bg-black/5 dark:hover:bg-white/5"
              >
                <div className="flex min-w-0 items-center gap-2.5">
                  <FolderIcon size={16} style={{ color: 'var(--mrd-accent)' }} />
                  <span className="truncate font-medium">{entry.name}</span>
                </div>
                <ChevronRightIcon
                  size={14}
                  style={{ color: 'var(--mrd-text-tertiary)' }}
                />
              </button>
            ))}
          </div>
        )}
      </div>
    </Dialog>
  )
}
