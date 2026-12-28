import { useState } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { AnimatePresence, motion } from 'motion/react'
import { Button, LinkButton } from '../components/Button'
import { Segmented } from '../components/Segmented'
import { Switch } from '../components/Switch'
import { AppShell } from '../components/AppShell'
import { Dialog } from '../components/Dialog'
import { DriveIcon, useDriveIcon } from '../components/DriveIcon'
import { GlassSelect, type GlassSelectOption } from '../components/GlassSelect'
import {
  ActivityIcon,
  CheckIcon,
  EditIcon,
  FolderIcon,
  GaugeIcon,
  PlusIcon,
  RefreshIcon,
  SlidersIcon,
  TrashIcon,
} from '../components/Icons'
import {
  P115BindPanel,
  createInitialP115BindState,
  toP115AccountPayload,
  validateP115BindState,
  type P115BindState,
} from '../components/P115BindPanel'
import { errorText } from '../lib/format'
import {
  create115Account,
  deleteAccount,
  fetchAccountRemovalImpact,
  isPluginDrive,
  fetchClientApps,
  fetchPlaybackPool,
  formatBytes,
  probeAccount,
  resetAccountGuard,
  speedtestAccount,
  updateAccount,
  updatePlaybackPoolSettings,
  type AccountProbeReport,
  type PoolAccountStatus,
  type SessionUserInfo,
  type StorageAccountSummary,
} from '../lib/api'

const ACCOUNT_ROLE_OPTIONS: GlassSelectOption[] = [
  { value: 'primary', label: '主存储账号' },
  { value: 'playback_pool', label: '播放分流池' },
  { value: 'user_alt', label: '备用小号' },
]

export function StoragePage({ user }: { user: SessionUserInfo }) {
  const queryClient = useQueryClient()
  const [showAdd, setShowAdd] = useState(false)
  const [bindState, setBindState] = useState<P115BindState>(() => createInitialP115BindState(false))
  const [accountRole, setAccountRole] = useState<'primary' | 'playback_pool'>('primary')
  const [formError, setFormError] = useState<string | null>(null)
  const [poolNotice, setPoolNotice] = useState<{ kind: 'success' | 'error'; text: string } | null>(null)
  const [probeReports, setProbeReports] = useState<Record<string, AccountProbeReport>>({})
  const [probingId, setProbingId] = useState<string | null>(null)
  const [removing, setRemoving] = useState<StorageAccountSummary | null>(null)
  const [tuningId, setTuningId] = useState<string | null>(null)
  const [renamingId, setRenamingId] = useState<string | null>(null)

  const poolQuery = useQuery({
    queryKey: ['playback-pool'],
    queryFn: fetchPlaybackPool,
    refetchInterval: 15_000,
  })
  const poolById = new Map((poolQuery.data?.accounts ?? []).map((a) => [a.id, a]))

  const poolSettingsMutation = useMutation({
    mutationFn: updatePlaybackPoolSettings,
    onSuccess: () => void queryClient.invalidateQueries({ queryKey: ['playback-pool'] }),
    onError: (err) =>
      setPoolNotice({ kind: 'error', text: errorText(err, '保存失败') }),
  })

  const speedtestMutation = useMutation({
    mutationFn: speedtestAccount,
    onMutate: () => setPoolNotice(null),
    onSuccess: () => void queryClient.invalidateQueries({ queryKey: ['playback-pool'] }),
    onError: (err) =>
      setPoolNotice({ kind: 'error', text: errorText(err, '测速失败') }),
  })

  const { accounts, iconOf } = useDriveIcon()

  const appsQuery = useQuery({
    queryKey: ['accounts', '115', 'client-apps'],
    queryFn: fetchClientApps,
  })

  const createMutation = useMutation({
    mutationFn: create115Account,
    onSuccess: async () => {
      setFormError(null)
      setShowAdd(false)
      setBindState(createInitialP115BindState(false))
      await queryClient.invalidateQueries({ queryKey: ['accounts'] })
      await queryClient.invalidateQueries({ queryKey: ['fs', 'sources'] })
      await queryClient.invalidateQueries({ queryKey: ['system', 'overview'] })
    },
    onError: (err) => {
      setFormError(errorText(err, '保存 115 账号失败'))
    },
  })

  const updateMutation = useMutation({
    mutationFn: ({
      accountId,
      payload,
    }: {
      accountId: string
      payload: {
        display_name?: string
        account_role?: string
        enabled?: boolean
        max_concurrency?: number
        daily_traffic_limit_bytes?: number
      }
    }) => updateAccount(accountId, payload),
    onSuccess: async () => {
      setPoolNotice({ kind: 'success', text: '存储池账号配置已更新' })
      setTuningId(null)
      setRenamingId(null)
      await queryClient.invalidateQueries({ queryKey: ['accounts'] })
      await queryClient.invalidateQueries({ queryKey: ['playback-pool'] })
      await queryClient.invalidateQueries({ queryKey: ['fs', 'sources'] })
      await queryClient.invalidateQueries({ queryKey: ['system', 'overview'] })
      await queryClient.invalidateQueries({ queryKey: ['plugins'] })
    },
    onError: (err) => {
      setPoolNotice({
        kind: 'error',
        text: errorText(err, '更新账号配置失败'),
      })
    },
  })

  const resetGuardMutation = useMutation({
    mutationFn: resetAccountGuard,
    onSuccess: async () => {
      setPoolNotice({ kind: 'success', text: '风控熔断已重置为半开探测状态，可点击探测验证连通性' })
      await queryClient.invalidateQueries({ queryKey: ['accounts'] })
    },
    onError: (err) => {
      setPoolNotice({
        kind: 'error',
        text: errorText(err, '重置风控失败'),
      })
    },
  })

  const deleteMutation = useMutation({
    mutationFn: deleteAccount,
    onSuccess: async () => {
      setRemoving(null)
      setPoolNotice(null)
      await queryClient.invalidateQueries({ queryKey: ['accounts'] })
      await queryClient.invalidateQueries({ queryKey: ['settings', 'cloud-workspace'] })
      await queryClient.invalidateQueries({ queryKey: ['fs', 'sources'] })
      await queryClient.invalidateQueries({ queryKey: ['system', 'overview'] })
    },
  })

  async function handleProbe(accountId: string) {
    setProbingId(accountId)
    setPoolNotice(null)
    try {
      const report = await probeAccount(accountId)
      setProbeReports((prev) => ({ ...prev, [accountId]: report }))
      await queryClient.invalidateQueries({ queryKey: ['accounts'] })
      if (!report.online) {
        setPoolNotice({ kind: 'error', text: report.error ?? '账号当前离线或凭据失效' })
      }
    } catch (err) {
      setPoolNotice({
        kind: 'error',
        text: errorText(err, '连通探测失败'),
      })
    } finally {
      setProbingId(null)
    }
  }

  function handleSaveAccount() {
    const err = validateP115BindState(bindState)
    if (err) {
      setFormError(err)
      return
    }
    setFormError(null)
    createMutation.mutate({
      account_role: accountRole,
      p115: toP115AccountPayload(bindState),
    })
  }

  const clientApps = appsQuery.data ?? []
  const appBySsoent = new Map(clientApps.map((opt) => [opt.ssoent, opt]))
  const channelsByUid = Array.from(
    accounts
      .filter((acct) => acct.driver_type === 'p115' && acct.enabled && acct.p115_uid)
      .reduce((map, acct) => {
        const uid = acct.p115_uid ?? ''
        const list = map.get(uid) ?? []
        list.push(acct.p115_ssoent ?? '未知')
        map.set(uid, list)
        return map
      }, new Map<string, string[]>()),
  )
  function toggleAddPanel() {
    if (!showAdd) {
      const occupied = new Set(accounts.filter((a) => a.enabled && a.p115_ssoent).map((a) => a.p115_ssoent))
      const free = clientApps.find((opt) => opt.recommended && !occupied.has(opt.ssoent)) ?? clientApps.find((opt) => !occupied.has(opt.ssoent))
      setBindState({ ...createInitialP115BindState(false), qrClientApp: free?.app ?? 'apple_tv', cookieClientApp: free?.app ?? 'apple_tv' })
    }
    setShowAdd(!showAdd)
  }

  return (
    <AppShell
      user={user}
      title="网盘号池管理"
      headerActions={
        <Button variant="primary" onClick={toggleAddPanel}>
          <PlusIcon size={14} />
          <span>{showAdd ? '收起绑定面板' : '绑定新 115 账号'}</span>
        </Button>
      }
    >
      <div className="space-y-5">
        <AnimatePresence initial={false}>
          {showAdd && (
            <motion.section
              initial={{ opacity: 0, y: -8 }}
              animate={{ opacity: 1, y: 0 }}
              exit={{ opacity: 0, y: -8 }}
              className="mrd-surface rounded-[22px] p-5 sm:p-6"
            >
              <div className="mb-4 flex flex-wrap items-center justify-between gap-2">
                <div>
                  <h2 className="text-sm font-semibold">新增 115 账号授权</h2>
                  <p className="text-xs" style={{ color: 'var(--mrd-text-tertiary)' }}>
                    所有 Cookie 与 OpenAPI Token 均会通过 AES-256-GCM 加密后写入凭据库
                  </p>
                </div>
                <Segmented
                  label="账号用途"
                  value={accountRole}
                  onChange={setAccountRole}
                  options={[
                    { value: 'primary', label: '主存储账号' },
                    { value: 'playback_pool', label: '播放分流小号' },
                  ]}
                />
              </div>

              <P115BindPanel
                mode="console"
                allowSkip={false}
                clientOptions={clientApps}
                existingAccounts={accounts}
                value={bindState}
                onChange={setBindState}
              />

              {formError && (
                <p className="mt-3 text-xs font-medium" style={{ color: 'var(--mrd-danger)' }}>
                  {formError}
                </p>
              )}

              <div className="mt-4 flex justify-end gap-2">
                <Button onClick={() => setShowAdd(false)}>
                  取消
                </Button>
                <Button variant="primary" disabled={createMutation.isPending} onClick={handleSaveAccount}>
                  {createMutation.isPending ? '正在加密保存…' : '加密保存此账号'}
                </Button>
              </div>
            </motion.section>
          )}
        </AnimatePresence>

        {poolNotice && (
          <div
            className="rounded-2xl px-4 py-2.5 text-xs font-medium"
            style={{
              backgroundColor:
                poolNotice.kind === 'success' ? 'var(--mrd-success-soft)' : 'var(--mrd-danger-soft)',
              color: poolNotice.kind === 'success' ? 'var(--mrd-success)' : 'var(--mrd-danger)',
            }}
          >
            {poolNotice.text}
          </div>
        )}

        {channelsByUid.length > 0 && (
          <div className="mrd-surface rounded-[18px] px-5 py-3 text-xs">
            <p className="font-medium">18 端通道分布</p>
            <div className="mt-1.5 flex flex-wrap gap-2">
              {channelsByUid.map(([uid, channels]) => (
                <span key={uid} className="rounded-full px-2.5 py-1 text-[11px]" style={{ backgroundColor: 'var(--mrd-bg-subtle)' }}>
                  UID {uid} · {channels.length} 个通道：{Array.from(new Set(channels)).join('、')}
                </span>
              ))}
            </div>
            <p className="mt-1.5 text-[11px]" style={{ color: 'var(--mrd-text-tertiary)' }}>
              同 UID 的正常通道会自动按并发与延迟均衡播放；触发风控、验证码或登录失效时会停止切换。
            </p>
          </div>
        )}

        {accounts.length > 0 && poolQuery.data && (
          <label className="mrd-surface flex cursor-pointer items-center justify-between gap-3 rounded-[18px] px-5 py-3 text-xs">
            <span className="font-medium">播放仅走小号</span>
            <Switch
              label="播放仅走小号"
              checked={poolQuery.data.settings.pool_only}
              disabled={poolSettingsMutation.isPending}
              onChange={(next) => poolSettingsMutation.mutate({ pool_only: next })}
            />
          </label>
        )}

        {accounts.length === 0 ? (
          <div className="mrd-surface rounded-[22px] p-8 text-center">
            <p className="text-sm font-semibold">暂未绑定任何 115 账号</p>
            <p className="mt-1.5 text-xs" style={{ color: 'var(--mrd-text-secondary)' }}>
              点击右上角「绑定新 115 账号」，支持 18 端独立防顶号扫码及官方 OpenAPI 授权。
            </p>
          </div>
        ) : (
          <div className="grid gap-4 lg:grid-cols-2">
            {accounts.map((acct) => {
              const drive = isPluginDrive(acct)
              const report = probeReports[acct.id]
              const usedRatio =
                report?.total_bytes && report.total_bytes > 0 && report.used_bytes !== null
                  ? Math.min(100, Math.round((report.used_bytes / report.total_bytes) * 100))
                  : null
              const guardStyle =
                acct.guard_state === 'closed'
                  ? { bg: 'var(--mrd-success-soft)', fg: 'var(--mrd-success)', label: '风控正常' }
                  : acct.guard_state === 'half_open'
                    ? { bg: 'var(--mrd-warning-soft)', fg: 'var(--mrd-warning)', label: '半开试探中' }
                    : { bg: 'var(--mrd-danger-soft)', fg: 'var(--mrd-danger)', label: '风控熔断中' }

              return (
                <div key={acct.id} className="mrd-surface flex flex-col justify-between gap-4 rounded-[22px] p-5">
                  <div>
                    <div className="flex items-start justify-between gap-3">
                      <div className="flex min-w-0 items-center gap-3">
                        <div
                          className="flex h-10 w-10 shrink-0 items-center justify-center rounded-xl"
                          style={{ backgroundColor: 'var(--mrd-accent-soft)', color: 'var(--mrd-accent)' }}
                        >
                          <DriveIcon src={iconOf(acct)} size={22} />
                        </div>
                        <div className="min-w-0">
                          {renamingId === acct.id ? (
                            <RenameForm
                              name={acct.display_name}
                              saving={updateMutation.isPending}
                              onSave={(name) =>
                                updateMutation.mutate({ accountId: acct.id, payload: { display_name: name } })
                              }
                              onCancel={() => setRenamingId(null)}
                            />
                          ) : (
                          <div className="flex items-center gap-1">
                            <h3 className="truncate text-sm font-semibold" title={acct.display_name}>
                              {acct.display_name}
                            </h3>
                            <Button
                              variant="ghost"
                              size="icon-sm"
                              aria-label={`重命名 ${acct.display_name}`}
                              onClick={() => setRenamingId(acct.id)}
                            >
                              <EditIcon size={13} />
                            </Button>
                            {report?.is_vip && (
                              <span
                                className="rounded-full px-2 py-0.5 text-[10px] font-semibold"
                                style={{ backgroundColor: 'var(--mrd-warning-soft)', color: 'var(--mrd-warning)' }}
                              >
                                VIP
                              </span>
                            )}
                          </div>
                          )}
                          <p className="text-xs" style={{ color: 'var(--mrd-text-tertiary)' }}>
                            {drive ? '插件网盘' : acct.p115_ssoent === 'OPENAPI' ? 'OpenAPI 官方通道' : acct.p115_ssoent ? `${appBySsoent.get(acct.p115_ssoent)?.label ?? '客户端通道'} (${acct.p115_ssoent})` : '扫码授权'}
                            {acct.p115_uid ? ` · UID ${acct.p115_uid}` : ''}
                          </p>
                        </div>
                      </div>

                      <div className="flex shrink-0 items-center gap-1.5">
                        <button
                          type="button"
                          disabled={drive}
                          onClick={() =>
                            updateMutation.mutate({
                              accountId: acct.id,
                              payload: { enabled: !acct.enabled },
                            })
                          }
                          className="cursor-pointer rounded-full px-2.5 py-1 text-[11px] font-medium disabled:cursor-default"
                          style={{
                            backgroundColor: acct.enabled
                              ? 'var(--mrd-success-soft)'
                              : 'var(--mrd-bg-subtle)',
                            color: acct.enabled ? 'var(--mrd-success)' : 'var(--mrd-text-tertiary)',
                          }}
                        >
                          {acct.enabled ? '已启用' : '已停用'}
                        </button>
                        {!drive && (
                          <Button
                            variant="ghost"
                            size="icon-sm"
                            onClick={() => {
                              deleteMutation.reset()
                              setRemoving(acct)
                            }}
                            title="移除账号并清理对应密文"
                            style={{ color: 'var(--mrd-danger)' }}
                          >
                            <TrashIcon size={15} />
                          </Button>
                        )}
                      </div>
                    </div>

                    {/* Status Badges + Role Selector */}
                    {!drive && (
                    <div className="mt-4 flex flex-wrap items-center gap-2 text-[11px]">
                      <span
                        className="rounded-full px-2.5 py-1 font-medium"
                        style={{ backgroundColor: guardStyle.bg, color: guardStyle.fg }}
                      >
                        {guardStyle.label}
                      </span>
                      <span
                        className="rounded-full px-2.5 py-1"
                        style={{ backgroundColor: 'var(--mrd-bg-subtle)' }}
                      >
                        健康分 {acct.health_score}
                      </span>
                      <PoolBadges live={poolById.get(acct.id)} />
                      <div className="ml-auto w-36">
                        <GlassSelect
                          ariaLabel="账号池角色"
                          value={acct.account_role}
                          onChange={(nextRole) =>
                            updateMutation.mutate({
                              accountId: acct.id,
                              payload: { account_role: nextRole },
                            })
                          }
                          options={ACCOUNT_ROLE_OPTIONS}
                        />
                      </div>
                    </div>
                    )}

                    {tuningId === acct.id && (
                      <PoolTuningForm
                        key={acct.id}
                        maxConcurrency={acct.max_concurrency}
                        dailyLimitBytes={acct.daily_traffic_limit_bytes}
                        saving={updateMutation.isPending}
                        onCancel={() => setTuningId(null)}
                        onSave={(payload) => updateMutation.mutate({ accountId: acct.id, payload })}
                      />
                    )}

                    {acct.guard_reason && acct.guard_state !== 'closed' && (
                      <p className="mt-2 text-[11px]" style={{ color: 'var(--mrd-warning)' }}>
                        最近风控记录：{acct.guard_reason}
                      </p>
                    )}

                    {/* Quota Bar (shown after live probe) */}
                    {report && (
                      <div
                        className="mt-3 rounded-2xl p-3 text-xs"
                        style={{ backgroundColor: 'var(--mrd-bg-subtle)' }}
                      >
                        {report.online ? (
                          <>
                            <div className="flex items-center justify-between gap-2 text-[11px]">
                              <span style={{ color: 'var(--mrd-success)' }}>
                                ● 在线（{drive ? '' : report.auth_mode === 'openapi' ? 'OpenAPI · ' : 'Cookie · '}
                                {report.user_name?.trim() ||
                                  (report.user_id ? `UID ${report.user_id}` : '已认证')}
                                ）
                              </span>
                              {report.total_bytes !== null && report.used_bytes !== null && (
                                <span className="font-mono" style={{ color: 'var(--mrd-text-secondary)' }}>
                                  {formatBytes(report.used_bytes)} / {formatBytes(report.total_bytes)}
                                </span>
                              )}
                            </div>
                            {usedRatio !== null && (
                              <>
                                <div className="mt-2 h-2 w-full overflow-hidden rounded-full bg-black/10 dark:bg-white/10">
                                  <div
                                    className="h-full rounded-full transition-all"
                                    style={{
                                      width: `${usedRatio}%`,
                                      backgroundColor: 'var(--mrd-accent)',
                                    }}
                                  />
                                </div>
                                {report.remain_bytes !== null && (
                                  <p
                                    className="mt-1.5 text-[10px]"
                                    style={{ color: 'var(--mrd-text-tertiary)' }}
                                  >
                                    已用 {usedRatio}% · 剩余可用 {formatBytes(report.remain_bytes)}
                                  </p>
                                )}
                              </>
                            )}
                          </>
                        ) : (
                          <p className="text-[11px]" style={{ color: 'var(--mrd-danger)' }}>
                            ● 离线：{report.error ?? '无法连接网盘接口'}
                          </p>
                        )}
                      </div>
                    )}
                  </div>

                  {/* Pool Action Bar */}
                  <div className="flex flex-wrap items-center gap-2 pt-1">
                    <Button disabled={!acct.enabled || probingId === acct.id} onClick={() => void handleProbe(acct.id)}>
                      <ActivityIcon size={14} />
                      <span>{probingId === acct.id ? '探测中…' : '探测连通与容量'}</span>
                    </Button>

                    {!drive && (<>
                    <Button
                      disabled={!acct.enabled || speedtestMutation.isPending}
                      onClick={() => speedtestMutation.mutate(acct.id)}
                    >
                      <GaugeIcon size={14} />
                      <span>
                        {speedtestMutation.isPending && speedtestMutation.variables === acct.id ? '测速中…' : '测速'}
                      </span>
                    </Button>

                    <Button onClick={() => setTuningId(tuningId === acct.id ? null : acct.id)}>
                      <SlidersIcon size={14} />
                      <span>播放设置</span>
                    </Button>
                    </>)}

                    {acct.guard_state !== 'closed' && (
                      <button
                        type="button"
                        disabled={resetGuardMutation.isPending}
                        onClick={() => resetGuardMutation.mutate(acct.id)}
                        className="inline-flex cursor-pointer items-center gap-1.5 rounded-xl px-3 py-1.5 text-xs font-medium"
                        style={{ backgroundColor: 'var(--mrd-warning-soft)', color: 'var(--mrd-warning)' }}
                      >
                        <RefreshIcon size={13} />
                        <span>重置风控</span>
                      </button>
                    )}

                    <LinkButton
                      variant="primary"
                      className="ml-auto"
                      to="/files"
                      search={{ source: 'p115', accountId: acct.id }}
                    >
                      <FolderIcon size={14} />
                      <span>浏览网盘文件</span>
                    </LinkButton>
                  </div>
                </div>
              )
            })}
          </div>
        )}
      </div>

      <RemoveAccountDialog
        account={removing}
        pending={deleteMutation.isPending}
        error={deleteMutation.error}
        onClose={() => setRemoving(null)}
        onConfirm={(id) => deleteMutation.mutate(id)}
        onRescan={() => {
          // The same client again renews this account instead of adding another.
          const app = clientApps.find((opt) => opt.ssoent === removing?.p115_ssoent)?.app ?? 'apple_tv'
          setBindState({ ...createInitialP115BindState(false), qrClientApp: app, cookieClientApp: app })
          setRemoving(null)
          setShowAdd(true)
          window.scrollTo({ top: 0, behavior: 'smooth' })
        }}
      />
    </AppShell>
  )
}

const GIB = 1024 ** 3

function PoolBadges({ live }: { live: PoolAccountStatus | undefined }) {
  if (!live) return null
  const chips = [
    live.score !== null ? `评分 ${Math.round(live.score)}` : null,
    `播放 ${live.active_streams}/${live.max_concurrency}`,
    live.daily_traffic_limit_bytes
      ? `今日 ${formatBytes(live.today_bytes)} / ${formatBytes(live.daily_traffic_limit_bytes)}`
      : `今日 ${formatBytes(live.today_bytes)}`,
    live.bandwidth_mbps !== null ? `${Math.round(live.bandwidth_mbps)} Mbps` : null,
    live.latency_p95_ms !== null ? `${Math.round(live.latency_p95_ms)} ms` : null,
  ].filter((c): c is string => c !== null)
  return (
    <>
      {live.gate && (
        <span
          className="rounded-full px-2.5 py-1 font-medium"
          style={{ backgroundColor: 'var(--mrd-warning-soft)', color: 'var(--mrd-warning)' }}
        >
          {live.gate}
        </span>
      )}
      {chips.map((chip) => (
        <span key={chip} className="rounded-full px-2.5 py-1" style={{ backgroundColor: 'var(--mrd-bg-subtle)' }}>
          {chip}
        </span>
      ))}
    </>
  )
}

function PoolTuningForm({
  maxConcurrency,
  dailyLimitBytes,
  saving,
  onCancel,
  onSave,
}: {
  maxConcurrency: number
  dailyLimitBytes: number | null
  saving: boolean
  onCancel: () => void
  onSave: (payload: { max_concurrency: number; daily_traffic_limit_bytes: number }) => void
}) {
  const [concurrency, setConcurrency] = useState(String(maxConcurrency))
  const [limitGb, setLimitGb] = useState(dailyLimitBytes ? String(Math.round(dailyLimitBytes / GIB)) : '')
  const conc = Number(concurrency)
  const gb = limitGb.trim() === '' ? 0 : Number(limitGb)
  const valid = Number.isInteger(conc) && conc >= 1 && conc <= 16 && Number.isFinite(gb) && gb >= 0

  return (
    <form
      className="mt-3 flex flex-wrap items-end gap-3 rounded-2xl p-3 text-xs"
      style={{ backgroundColor: 'var(--mrd-bg-subtle)' }}
      onSubmit={(e) => {
        e.preventDefault()
        if (valid) onSave({ max_concurrency: conc, daily_traffic_limit_bytes: Math.round(gb * GIB) })
      }}
    >
      <label className="flex flex-col gap-1">
        <span style={{ color: 'var(--mrd-text-secondary)' }}>同时播放</span>
        <input
          type="number"
          min={1}
          max={16}
          value={concurrency}
          onChange={(e) => setConcurrency(e.target.value)}
          className="mrd-input !w-24 !py-1.5"
        />
      </label>
      <label className="flex flex-col gap-1">
        <span style={{ color: 'var(--mrd-text-secondary)' }}>每日流量（GB）</span>
        <input
          type="number"
          min={0}
          value={limitGb}
          placeholder="不限"
          onChange={(e) => setLimitGb(e.target.value)}
          className="mrd-input !w-28 !py-1.5"
        />
      </label>
      <div className="ml-auto flex gap-2">
        <Button onClick={onCancel} style={{ backgroundColor: 'var(--mrd-bg-popover)' }}>
          取消
        </Button>
        <Button variant="primary" type="submit" disabled={!valid || saving}>
          保存
        </Button>
      </div>
    </form>
  )
}

function RenameForm({
  name,
  saving,
  onSave,
  onCancel,
}: {
  name: string
  saving: boolean
  onSave: (name: string) => void
  onCancel: () => void
}) {
  const [draft, setDraft] = useState(name)
  return (
    <form
      className="flex items-center gap-1"
      onSubmit={(e) => {
        e.preventDefault()
        const next = draft.trim()
        if (next && next !== name) onSave(next)
        else onCancel()
      }}
    >
      <input
        autoFocus
        value={draft}
        maxLength={40}
        aria-label="账号名称"
        onChange={(e) => setDraft(e.target.value)}
        onKeyDown={(e) => e.key === 'Escape' && onCancel()}
        className="mrd-input mrd-input-sm min-w-0 flex-1"
      />
      <Button variant="ghost" size="icon-sm" type="submit" disabled={saving} aria-label="保存名称">
        <CheckIcon size={14} />
      </Button>
    </form>
  )
}

function RemoveAccountDialog({
  account,
  pending,
  error,
  onClose,
  onConfirm,
  onRescan,
}: {
  account: StorageAccountSummary | null
  pending: boolean
  error: Error | null
  onClose: () => void
  onConfirm: (accountId: string) => void
  onRescan: () => void
}) {
  const query = useQuery({
    queryKey: ['accounts', account?.id, 'removal-impact'],
    queryFn: () => fetchAccountRemovalImpact(account?.id ?? ''),
    enabled: account !== null,
    staleTime: 0,
    gcTime: 0,
  })
  const impact = query.data
  const failure = error ?? query.error

  return (
    <Dialog
      open={account !== null}
      onClose={onClose}
      title={`删除「${account?.display_name ?? ''}」？`}
      footer={
        <>
          <Button variant="tonal" className="mr-auto" onClick={onRescan}>
            重新扫码
          </Button>
          <Button onClick={onClose}>取消</Button>
          <Button variant="danger" disabled={!impact || pending} onClick={() => account && onConfirm(account.id)}>
            {pending ? '删除中…' : '删除'}
          </Button>
        </>
      }
    >
      <div className="space-y-2 text-xs leading-relaxed">
        {impact?.handed_over ? (
          <p>同一 115 号还有别的登录端，影片和默认目录会转给它，不受影响。</p>
        ) : impact ? (
          <>
            {impact.titles > 0 && (
              <p style={{ color: 'var(--mrd-danger)' }}>
                {impact.titles} 部作品的文件在这个账号里，删除后无法播放。要恢复，得重新添加账号并重新扫描媒体库。
              </p>
            )}
            {impact.holds_workspace && <p>默认目录属于这个账号。重新添加同一个 115 号会自动接上，换别的号要重新选择。</p>}
          </>
        ) : null}
        {!impact?.handed_over && <p>登录失效或提示风险时不用删除，用同一个登录端重新扫码就会更新这个账号。</p>}
        {failure && <p style={{ color: 'var(--mrd-danger)' }}>{errorText(failure, '操作失败')}</p>}
      </div>
    </Dialog>
  )
}
