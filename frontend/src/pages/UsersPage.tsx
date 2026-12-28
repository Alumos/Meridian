import { useState, type FormEvent } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { AnimatePresence, motion } from 'motion/react'
import { Button } from '../components/Button'
import { Segmented } from '../components/Segmented'
import { notify } from '../components/Toaster'
import { Switch } from '../components/Switch'
import { ConfirmDialog, Dialog } from '../components/Dialog'
import { AppShell } from '../components/AppShell'
import { GlassSelect } from '../components/GlassSelect'
import {
  CheckIcon,
  CloudIcon,
  EditIcon,
  LibraryIcon,
  PlusIcon,
  RefreshIcon,
  TrashIcon,
} from '../components/Icons'
import { errorText } from '../lib/format'
import {
  ApiClientError,
  createUser,
  deleteUser,
  fetchAccounts,
  fetchLibraries,
  fetchUsers,
  updateUser,
  type LibraryRecord,
  type PlaybackAccountPolicy,
  type SessionUserInfo,
  type StorageAccountSummary,
  type UserManagementItem,
  type UserRoleType,
} from '../lib/api'

const ROLE_OPTIONS: { value: UserRoleType; label: string; description: string }[] = [
  { value: 'member', label: '家庭成员', description: '可进入网页影院与 Emby/Infuse 观影，受所分配媒体库范围约束' },
  { value: 'guest', label: '访客账号', description: '适合亲友临时或受限观影，仅可查看授权媒体库并同步个人进度' },
  { value: 'super_admin', label: '超级管理员', description: '拥有完整后台管理权限与全部系统配置操作权限' },
]

function roleBadgeStyle(role: UserRoleType) {
  if (role === 'super_admin') {
    return { bg: 'var(--mrd-accent-soft)', color: 'var(--mrd-accent)', label: '超级管理员' }
  }
  if (role === 'member') {
    return { bg: 'var(--mrd-success-soft)', color: 'var(--mrd-success)', label: '家庭成员' }
  }
  return { bg: 'var(--mrd-bg-subtle)', color: 'var(--mrd-text-secondary)', label: '访客' }
}

function libraryKindLabel(kind: string): string {
  switch (kind) {
    case 'movie':
      return '电影'
    case 'tv':
      return '剧集'
    case 'anime':
      return '动画'
    default:
      return kind
  }
}

export function UsersPage({ user }: { user: SessionUserInfo }) {
  const queryClient = useQueryClient()
  const [modalMode, setModalMode] = useState<'create' | 'edit' | null>(null)
  const [editingTarget, setEditingTarget] = useState<UserManagementItem | null>(null)
  const [deleteTarget, setDeleteTarget] = useState<UserManagementItem | null>(null)

  const usersQuery = useQuery({
    queryKey: ['users'],
    queryFn: fetchUsers,
  })
  const librariesQuery = useQuery({
    queryKey: ['libraries'],
    queryFn: fetchLibraries,
  })
  const accountsQuery = useQuery({
    queryKey: ['accounts'],
    queryFn: fetchAccounts,
  })

  const users = usersQuery.data ?? []
  const libraries = librariesQuery.data ?? []
  const p115Accounts = (accountsQuery.data ?? []).filter((a) => a.driver_type === 'p115')
  const libraryMap = new Map(libraries.map((lib) => [lib.id, lib]))

  const toggleDisabledMutation = useMutation({
    mutationFn: ({ id, disabled }: { id: string; disabled: boolean }) =>
      updateUser(id, { disabled }),
    onSuccess: (updated) => {
      notify({
        kind: 'ok',
        text: updated.disabled
          ? `已停用账号 ${updated.username}，原有登录会话已即时失效。`
          : `已重新启用账号 ${updated.username}。`,
      })
      void queryClient.invalidateQueries({ queryKey: ['users'] })
    },
    onError: (err) => {
      notify({
        kind: 'err',
        text: errorText(err, '更新账号状态失败，请稍后重试。'),
      })
    },
  })

  const deleteMutation = useMutation({
    mutationFn: (id: string) => deleteUser(id),
    onSuccess: () => {
      setDeleteTarget(null)
      notify({ kind: 'ok', text: '已删除该用户账号及其全部登录令牌。' })
      void queryClient.invalidateQueries({ queryKey: ['users'] })
    },
    onError: (err) => {
      notify({
        kind: 'err',
        text: errorText(err, '删除账号失败，请稍后重试。'),
      })
    },
  })

  return (
    <AppShell
      user={user}
      title="用户与权限"
      headerActions={
        <div className="flex items-center gap-2">
          <Button onClick={() => void usersQuery.refetch()}>
            <RefreshIcon size={14} />
            <span>刷新</span>
          </Button>
          <Button
            variant="primary"
            onClick={() => {
              setEditingTarget(null)
              setModalMode('create')
            }}
          >
            <PlusIcon size={14} />
            <span>新增用户</span>
          </Button>
        </div>
      }
    >
      <motion.div
        initial={{ opacity: 0, y: 8 }}
        animate={{ opacity: 1, y: 0 }}
        transition={{ duration: 0.22 }}
        className="space-y-5"
      >
        {usersQuery.isLoading ? (
          <div className="mrd-surface rounded-3xl p-8 text-center text-xs" style={{ color: 'var(--mrd-text-secondary)' }}>
            正在加载用户列表与权限配置…
          </div>
        ) : (
          <div className="grid gap-4 md:grid-cols-2">
            {users.map((item) => {
              const roleMeta = roleBadgeStyle(item.role)
              const isSelf = item.id === user.id
              const assignedLibs = item.allowed_library_ids
                .map((id) => libraryMap.get(id)?.name)
                .filter((n): n is string => Boolean(n))
              const allLibsVisible = item.allowed_library_ids.length === 0

              return (
                <article
                  key={item.id}
                  className="mrd-surface flex flex-col justify-between gap-4 rounded-[22px] p-5"
                  style={{ opacity: item.disabled ? 0.72 : 1 }}
                >
                  <div className="space-y-3">
                    <div className="flex items-start justify-between gap-3">
                      <div className="flex items-center gap-3 min-w-0">
                        <div
                          className="flex h-10 w-10 shrink-0 items-center justify-center rounded-2xl text-sm font-semibold"
                          style={{ backgroundColor: roleMeta.bg, color: roleMeta.color }}
                        >
                          {item.username.slice(0, 1).toUpperCase()}
                        </div>
                        <div className="min-w-0">
                          <div className="flex flex-wrap items-center gap-2">
                            <h2 className="truncate text-sm font-semibold">{item.username}</h2>
                            <span
                              className="rounded-full px-2 py-0.5 text-[10px] font-medium"
                              style={{ backgroundColor: roleMeta.bg, color: roleMeta.color }}
                            >
                              {roleMeta.label}
                            </span>
                            {isSelf && (
                              <span
                                className="rounded-full px-2 py-0.5 text-[10px] font-medium"
                                style={{
                                  backgroundColor: 'var(--mrd-bg-subtle)',
                                  color: 'var(--mrd-text-secondary)',
                                }}
                              >
                                当前账号
                              </span>
                            )}
                          </div>
                          <p className="mt-0.5 text-[11px]" style={{ color: 'var(--mrd-text-tertiary)' }}>
                            并发上限 {item.max_concurrent_streams} 路
                            {item.max_content_rating ? ` · 分级上限 ${item.max_content_rating}` : ''}
                            {item.can_request && item.role !== 'super_admin' ? ' · 可求片' : ''}
                          </p>
                        </div>
                      </div>

                      <span
                        className="inline-flex shrink-0 items-center gap-1 rounded-full px-2.5 py-0.5 text-[11px] font-medium"
                        style={{
                          backgroundColor: item.disabled
                            ? 'var(--mrd-danger-soft)'
                            : 'var(--mrd-success-soft)',
                          color: item.disabled ? 'var(--mrd-danger)' : 'var(--mrd-success)',
                        }}
                      >
                        <span
                          className="h-1.5 w-1.5 rounded-full"
                          style={{
                            backgroundColor: item.disabled
                              ? 'var(--mrd-danger)'
                              : 'var(--mrd-success)',
                          }}
                        />
                        {item.disabled ? '已停用' : '正常'}
                      </span>
                    </div>

                    <div
                      className="space-y-2 rounded-2xl border p-3.5 text-xs"
                      style={{
                        backgroundColor: 'var(--mrd-bg-subtle)',
                        borderColor: 'var(--mrd-border-subtle)',
                      }}
                    >
                      <div className="flex items-start justify-between gap-3">
                        <span className="inline-flex shrink-0 items-center gap-1.5" style={{ color: 'var(--mrd-text-secondary)' }}>
                          <LibraryIcon size={13} />
                          可见媒体库
                        </span>
                        <div className="flex flex-wrap justify-end gap-1">
                          {allLibsVisible ? (
                            <span
                              className="rounded-lg px-2 py-0.5 text-[11px] font-medium"
                              style={{
                                backgroundColor: 'var(--mrd-success-soft)',
                                color: 'var(--mrd-success)',
                              }}
                            >
                              全部媒体库
                            </span>
                          ) : assignedLibs.length > 0 ? (
                            assignedLibs.map((name) => (
                              <span
                                key={name}
                                className="rounded-lg px-2 py-0.5 text-[11px]"
                                style={{
                                  backgroundColor: 'var(--mrd-bg-popover)',
                                  color: 'var(--mrd-text-primary)',
                                }}
                              >
                                {name}
                              </span>
                            ))
                          ) : (
                            <span style={{ color: 'var(--mrd-warning)' }}>仅限指定媒体库</span>
                          )}
                        </div>
                      </div>

                      <div className="flex items-center justify-between gap-3">
                        <span className="inline-flex shrink-0 items-center gap-1.5" style={{ color: 'var(--mrd-text-secondary)' }}>
                          <CloudIcon size={13} />
                          115 播放账号
                        </span>
                        <div className="flex flex-wrap items-center justify-end gap-1.5">
                          <span className="font-medium">
                            {item.personal_p115_account_name ?? '跟随片源默认账号'}
                          </span>
                          {item.personal_p115_acct_id && (
                            <span
                              className="rounded-md px-1.5 py-0.5 text-[10px] font-medium"
                              style={{
                                backgroundColor:
                                  item.playback_account_policy === 'strict'
                                    ? 'var(--mrd-warning-soft)'
                                    : 'var(--mrd-accent-soft)',
                                color:
                                  item.playback_account_policy === 'strict'
                                    ? 'var(--mrd-warning)'
                                    : 'var(--mrd-accent)',
                              }}
                            >
                              {item.playback_account_policy === 'strict'
                                ? '严格仅用小号'
                                : '优先指定小号'}
                            </span>
                          )}
                        </div>
                      </div>
                    </div>
                  </div>

                  <div className="flex flex-wrap items-center justify-between gap-2 pt-1">
                    <Button
                      variant="tonal"
                      onClick={() => {
                        setEditingTarget(item)
                        setModalMode('edit')
                      }}
                    >
                      <EditIcon size={13} />
                      <span>编辑权限与小号</span>
                    </Button>

                    <div className="flex items-center gap-2">
                      <Button
                        disabled={toggleDisabledMutation.isPending || isSelf}
                        onClick={() =>
                          toggleDisabledMutation.mutate({
                            id: item.id,
                            disabled: !item.disabled,
                          })
                        }
                        title={isSelf ? '不能停用当前登录的管理员' : undefined}
                      >
                        {item.disabled ? '重新启用' : '停用账号'}
                      </Button>

                      <Button
                        variant="danger-soft"
                        disabled={isSelf}
                        onClick={() => setDeleteTarget(item)}
                        title={isSelf ? '不能删除当前正在登录的账号' : '删除用户'}
                      >
                        <TrashIcon size={13} />
                        <span>删除</span>
                      </Button>
                    </div>
                  </div>
                </article>
              )
            })}
          </div>
        )}
      </motion.div>

      <AnimatePresence>
        {modalMode && (
          <UserEditorModal
            mode={modalMode}
            existing={editingTarget}
            libraries={libraries}
            p115Accounts={p115Accounts}
            currentUserId={user.id}
            onClose={() => {
              setModalMode(null)
              setEditingTarget(null)
            }}
            onSaved={(msg) => {
              setModalMode(null)
              setEditingTarget(null)
              notify({ kind: 'ok', text: msg })
              void queryClient.invalidateQueries({ queryKey: ['users'] })
            }}
          />
        )}
      </AnimatePresence>

      <ConfirmDialog
        open={deleteTarget !== null}
        onClose={() => setDeleteTarget(null)}
        onConfirm={() => deleteTarget && deleteMutation.mutate(deleteTarget.id)}
        title={`删除账号 ${deleteTarget?.username ?? ''}`}
        confirmLabel={deleteMutation.isPending ? '正在删除…' : '删除'}
        pending={deleteMutation.isPending}
        danger
      >
        该成员的登录会话与观看记录将一并清理，不可撤销。
      </ConfirmDialog>
    </AppShell>
  )
}

function UserEditorModal({
  mode,
  existing,
  libraries,
  p115Accounts,
  currentUserId,
  onClose,
  onSaved,
}: {
  mode: 'create' | 'edit'
  existing: UserManagementItem | null
  libraries: LibraryRecord[]
  p115Accounts: StorageAccountSummary[]
  currentUserId: string
  onClose: () => void
  onSaved: (message: string) => void
}) {
  const [username, setUsername] = useState(existing?.username ?? '')
  const [password, setPassword] = useState('')
  const [role, setRole] = useState<UserRoleType>(existing?.role ?? 'member')
  const [allLibs, setAllLibs] = useState(
    existing ? existing.allowed_library_ids.length === 0 : true,
  )
  const [selectedLibIds, setSelectedLibIds] = useState<string[]>(
    existing?.allowed_library_ids ?? [],
  )
  const [assignedAcctId, setAssignedAcctId] = useState<string>(
    existing?.personal_p115_acct_id ?? '__follow__',
  )
  const [playbackPolicy, setPlaybackPolicy] = useState<PlaybackAccountPolicy>(
    existing?.playback_account_policy ?? 'prefer',
  )
  const [maxStreams, setMaxStreams] = useState(String(existing?.max_concurrent_streams ?? 3))
  const [maxRating, setMaxRating] = useState(existing?.max_content_rating ?? '')
  const [canRequest, setCanRequest] = useState(existing?.can_request ?? false)
  const [disabled, setDisabled] = useState(existing?.disabled ?? false)
  const [formError, setFormError] = useState<string | null>(null)

  const saveMutation = useMutation({
    mutationFn: async () => {
      const effectiveLibs = allLibs ? [] : selectedLibIds
      const parsedStreams = Math.max(1, Math.min(20, Number.parseInt(maxStreams, 10) || 3))
      const effectiveAcct = assignedAcctId === '__follow__' ? null : assignedAcctId
      const effectiveRating = maxRating.trim() ? maxRating.trim() : null

      if (mode === 'create') {
        if (!username.trim()) {
          throw new Error('请输入用户名')
        }
        if (password.length < 6) {
          throw new Error('登录密码长度至少需要 6 位字符')
        }
        if (!allLibs && effectiveLibs.length === 0) {
          throw new Error('选择仅限勾选媒体库时，请至少勾选 1 个媒体库')
        }
        return createUser({
          username: username.trim(),
          password,
          role,
          allowed_library_ids: effectiveLibs,
          max_content_rating: effectiveRating,
          max_concurrent_streams: parsedStreams,
          personal_p115_acct_id: effectiveAcct,
          playback_account_policy: playbackPolicy,
          can_request: canRequest,
        })
      }

      if (!existing) {
        throw new Error('缺少待编辑的用户记录')
      }
      if (!allLibs && effectiveLibs.length === 0) {
        throw new Error('选择仅限勾选媒体库时，请至少勾选 1 个媒体库')
      }
      if (password && password.length < 6) {
        throw new Error('重置密码长度至少需要 6 位字符')
      }

      return updateUser(existing.id, {
        role,
        allowed_library_ids: effectiveLibs,
        max_content_rating: effectiveRating,
        max_concurrent_streams: parsedStreams,
        personal_p115_acct_id: effectiveAcct,
        playback_account_policy: playbackPolicy,
        can_request: canRequest,
        disabled,
        new_password: password.trim() ? password : undefined,
      })
    },
    onSuccess: (saved) => {
      onSaved(
        mode === 'create'
          ? `已创建用户 ${saved.username}，现可直接登录网页影院或 Emby / Infuse 客户端。`
          : `已保存用户 ${saved.username} 的媒体库权限与 115 播放设置，权限已即时生效。`,
      )
    },
    onError: (err) => {
      if (err instanceof ApiClientError) {
        setFormError(err.detail)
      } else if (err instanceof Error) {
        setFormError(err.message)
      } else {
        setFormError('保存用户信息失败，请稍后重试')
      }
    },
  })

  function toggleLibrary(id: string) {
    setSelectedLibIds((prev) =>
      prev.includes(id) ? prev.filter((item) => item !== id) : [...prev, id],
    )
  }

  function handleSubmit(e: FormEvent) {
    e.preventDefault()
    setFormError(null)
    saveMutation.mutate()
  }

  const accountOptions = [
    {
      value: '__follow__',
      label: '跟随片源默认账号',
      description: '影片所在 115 账号直接生成直链，不单独改走小号',
    },
    ...p115Accounts.map((acct) => ({
      value: acct.id,
      label: acct.display_name,
      description: acct.enabled ? '账号状态正常，可分配用于直连观影' : '当前处于停用状态',
    })),
  ]

  const isEditingSelf = mode === 'edit' && existing?.id === currentUserId

  return (
    <Dialog
      onClose={onClose}
      width="lg"
      title={mode === 'create' ? '新增成员' : `编辑 ${existing?.username ?? ''}`}
      footer={
        <>
          <Button onClick={onClose}>取消</Button>
          <Button type="submit" form="user-editor" variant="primary" disabled={saveMutation.isPending}>
            {saveMutation.isPending ? '正在保存…' : mode === 'create' ? '创建' : '保存'}
          </Button>
        </>
      }
    >
      <form id="user-editor" onSubmit={handleSubmit} className="space-y-5">
        <div className="grid gap-4 sm:grid-cols-2">
          <div>
            <label className="mb-1.5 block text-xs font-medium" style={{ color: 'var(--mrd-text-secondary)' }}>
              登录用户名
            </label>
            <input
              type="text"
              value={username}
              onChange={(e) => setUsername(e.target.value)}
              disabled={mode === 'edit'}
              placeholder="例如 family 或 xiaoming"
              className="mrd-input disabled:opacity-65"
            />
          </div>

          <div>
            <label className="mb-1.5 block text-xs font-medium" style={{ color: 'var(--mrd-text-secondary)' }}>
              {mode === 'create' ? '登录密码' : '重置登录密码'}
            </label>
            <input
              type="password"
              value={password}
              onChange={(e) => setPassword(e.target.value)}
              placeholder={mode === 'create' ? '至少 6 位字符' : '留空则保留原密码不变'}
              className="mrd-input"
            />
          </div>
        </div>

        <div className="grid gap-4 sm:grid-cols-3">
          <div className="sm:col-span-1">
            <label className="mb-1.5 block text-xs font-medium" style={{ color: 'var(--mrd-text-secondary)' }}>
              账号角色
            </label>
            <GlassSelect
              value={role}
              onChange={(val) => setRole(val as UserRoleType)}
              options={ROLE_OPTIONS}
              ariaLabel="选择账号角色"
            />
          </div>

          <div>
            <label className="mb-1.5 block text-xs font-medium" style={{ color: 'var(--mrd-text-secondary)' }}>
              最大并发播放路数
            </label>
            <input
              type="number"
              min={1}
              max={20}
              value={maxStreams}
              onChange={(e) => setMaxStreams(e.target.value)}
              className="mrd-input"
            />
          </div>

          <div>
            <label className="mb-1.5 block text-xs font-medium" style={{ color: 'var(--mrd-text-secondary)' }}>
              内容分级上限
            </label>
            <input
              type="text"
              value={maxRating}
              onChange={(e) => setMaxRating(e.target.value)}
              placeholder="留空不限制，例如 PG-13"
              className="mrd-input"
            />
          </div>
        </div>

        <div
          className="space-y-3 rounded-2xl border p-4"
          style={{ borderColor: 'var(--mrd-border-subtle)', backgroundColor: 'var(--mrd-bg-subtle)' }}
        >
          <div className="flex flex-wrap items-center justify-between gap-2">
            <div>
              <p className="text-xs font-semibold">可见媒体库权限</p>
              <p className="text-[11px]" style={{ color: 'var(--mrd-text-tertiary)' }}>
                控制网页影院、搜索及 Emby / Infuse 客户端能看到的媒体库范围
              </p>
            </div>
            <Segmented
              size="sm"
              label="可见媒体库范围"
              value={allLibs ? 'all' : 'some'}
              onChange={(v) => setAllLibs(v === 'all')}
              options={[
                { value: 'all', label: '全部媒体库' },
                { value: 'some', label: '指定可见媒体库' },
              ]}
            />
          </div>

          {!allLibs && (
            <div className="grid gap-2 sm:grid-cols-2 md:grid-cols-3">
              {libraries.map((lib) => {
                const checked = selectedLibIds.includes(lib.id)
                return (
                  <button
                    key={lib.id}
                    type="button"
                    onClick={() => toggleLibrary(lib.id)}
                    className="flex cursor-pointer items-center justify-between gap-2 rounded-xl border px-3 py-2 text-left text-xs transition-all"
                    style={{
                      backgroundColor: checked
                        ? 'var(--mrd-accent-soft)'
                        : 'var(--mrd-bg-popover)',
                      borderColor: checked ? 'var(--mrd-accent)' : 'var(--mrd-border-subtle)',
                      color: checked ? 'var(--mrd-accent)' : 'var(--mrd-text-primary)',
                    }}
                  >
                    <div className="min-w-0">
                      <p className="truncate font-medium">{lib.name}</p>
                      <p className="text-[10px] opacity-75">{libraryKindLabel(lib.media_kind)}</p>
                    </div>
                    <span
                      className="flex h-4 w-4 shrink-0 items-center justify-center rounded-md border"
                      style={{
                        backgroundColor: checked ? 'var(--mrd-accent)' : 'transparent',
                        borderColor: checked ? 'var(--mrd-accent)' : 'var(--mrd-border-strong)',
                        color: '#ffffff',
                      }}
                    >
                      {checked && <CheckIcon size={11} />}
                    </span>
                  </button>
                )
              })}
            </div>
          )}
        </div>

        <div
          className="space-y-3 rounded-2xl border p-4"
          style={{ borderColor: 'var(--mrd-border-subtle)', backgroundColor: 'var(--mrd-bg-subtle)' }}
        >
          <div>
            <p className="text-xs font-semibold">专属 115 播放账号分配</p>
            <p className="text-[11px]" style={{ color: 'var(--mrd-text-tertiary)' }}>
              为该成员绑定专属 115 小号取直链；若只配置一个主号，可保留为跟随片源默认账号
            </p>
          </div>

          <GlassSelect
            value={assignedAcctId}
            onChange={setAssignedAcctId}
            options={accountOptions}
            ariaLabel="选择 115 播放账号"
          />

          {assignedAcctId !== '__follow__' && (
            <div className="grid gap-2.5 sm:grid-cols-2">
              <button
                type="button"
                onClick={() => setPlaybackPolicy('prefer')}
                className="cursor-pointer rounded-2xl border p-3 text-left transition-all"
                style={{
                  backgroundColor:
                    playbackPolicy === 'prefer'
                      ? 'var(--mrd-accent-soft)'
                      : 'var(--mrd-bg-popover)',
                  borderColor:
                    playbackPolicy === 'prefer'
                      ? 'var(--mrd-accent)'
                      : 'var(--mrd-border-subtle)',
                }}
              >
                <p className="text-xs font-semibold">优先使用指定小号</p>
                <p className="mt-1 text-[11px] leading-relaxed" style={{ color: 'var(--mrd-text-secondary)' }}>
                  指定 115 小号存在同校验文件时直接走小号 302 播放，缺片时自动回退片源账号保证正常观影
                </p>
              </button>

              <button
                type="button"
                onClick={() => setPlaybackPolicy('strict')}
                className="cursor-pointer rounded-2xl border p-3 text-left transition-all"
                style={{
                  backgroundColor:
                    playbackPolicy === 'strict'
                      ? 'var(--mrd-warning-soft)'
                      : 'var(--mrd-bg-popover)',
                  borderColor:
                    playbackPolicy === 'strict'
                      ? 'var(--mrd-warning)'
                      : 'var(--mrd-border-subtle)',
                }}
              >
                <p className="text-xs font-semibold">严格仅用指定小号</p>
                <p className="mt-1 text-[11px] leading-relaxed" style={{ color: 'var(--mrd-text-secondary)' }}>
                  仅在该小号内已同步对应影片文件时允许取链播放，绝不消耗主号配额或回退主号
                </p>
              </button>
            </div>
          )}
        </div>

        {role !== 'super_admin' && (
          <div className="flex items-center justify-between rounded-2xl border px-4 py-3" style={{ borderColor: 'var(--mrd-border-subtle)' }}>
            <div>
              <p className="text-xs font-medium">允许求片</p>
              <p className="text-[11px]" style={{ color: 'var(--mrd-text-tertiary)' }}>
                可以浏览发现页的片单，搜索影片并提交求片
              </p>
            </div>
            <Switch label="允许求片" checked={canRequest} onChange={setCanRequest} />
          </div>
        )}

        {mode === 'edit' && (
          <div className="flex items-center justify-between rounded-2xl border px-4 py-3" style={{ borderColor: 'var(--mrd-border-subtle)' }}>
            <div>
              <p className="text-xs font-medium">停用此账号</p>
              <p className="text-[11px]" style={{ color: 'var(--mrd-text-tertiary)' }}>
                停用后该成员无法登录且现有网页与 Emby 令牌立即全部吊销
              </p>
            </div>
            <Switch label="停用此账号" checked={disabled} disabled={isEditingSelf} onChange={setDisabled} />
          </div>
        )}

        {formError && (
          <div
            role="alert"
            className="rounded-xl px-3.5 py-2.5 text-xs font-medium"
            style={{ backgroundColor: 'var(--mrd-danger-soft)', color: 'var(--mrd-danger)' }}
          >
            {formError}
          </div>
        )}
      </form>
    </Dialog>
  )
}
