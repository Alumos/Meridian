import { useEffect, useRef, useState } from 'react'
import { useMutation } from '@tanstack/react-query'
import { motion } from 'motion/react'
import { Button } from './Button'
import { Segmented } from './Segmented'
import { CheckIcon, KeyIcon, QrCodeIcon, RefreshIcon } from './Icons'
import { GlassSelect } from './GlassSelect'
import { QrCodeSvg } from './QrCodeSvg'
import { errorText } from '../lib/format'
import {
  pollConsole115Qr,
  pollConsoleOpenApiQr,
  pollP115Qr,
  pollWizardOpenApiQr,
  startConsole115Qr,
  startConsoleOpenApiQr,
  startP115Qr,
  startWizardOpenApiQr,
  type P115AccountInputPayload,
  type P115ClientOption,
  type QrPollResponse,
  type StorageAccountSummary,
} from '../lib/api'

export type P115AuthTab = 'qr' | 'openapi_qr' | 'cookie' | 'openapi_token' | 'skip'

export interface P115BindState {
  tab: P115AuthTab
  displayName: string
  qrClientApp: string
  qrConfirmed: {
    pendingCredentialId: string
    uid: string
    userName: string
    ssoent: string
  } | null
  cookieClientApp: string
  cookieText: string
  openApiClientId: string
  openApiConfirmed: {
    pendingCredentialId: string
    uid: string
    userName: string
  } | null
  openApiAccessToken: string
  openApiRefreshToken: string
}

export function createInitialP115BindState(allowSkip: boolean): P115BindState {
  return {
    tab: allowSkip ? 'qr' : 'qr',
    displayName: '',
    qrClientApp: 'apple_tv',
    qrConfirmed: null,
    cookieClientApp: 'apple_tv',
    cookieText: '',
    openApiClientId: '',
    openApiConfirmed: null,
    openApiAccessToken: '',
    openApiRefreshToken: '',
  }
}

export function validateP115BindState(state: P115BindState): string | null {
  if (state.tab === 'skip') return null
  if (state.tab === 'qr' && !state.qrConfirmed) {
    return '请先完成 115 Cookie 扫码并在手机确认，或切换其他接入方式'
  }
  if (state.tab === 'openapi_qr' && !state.openApiConfirmed) {
    return '请先填写 AppID 并完成 115 OpenAPI 扫码授权，或切换其他接入方式'
  }
  if (state.tab === 'cookie') {
    const trimmed = state.cookieText.trim()
    if (!trimmed.includes('UID=') || !trimmed.includes('CID=')) {
      return '请填写包含 UID=... 与 CID=... 的完整 115 Cookie'
    }
  }
  if (state.tab === 'openapi_token' && !state.openApiAccessToken.trim()) {
    return '请填写有效的 115 OpenAPI Access Token'
  }
  return null
}

export function toP115AccountPayload(state: P115BindState): P115AccountInputPayload {
  const displayName = state.displayName.trim() || undefined
  switch (state.tab) {
    case 'qr':
      if (!state.qrConfirmed) return { mode: 'skip' }
      return {
        mode: 'qr',
        pending_credential_id: state.qrConfirmed.pendingCredentialId,
        display_name: displayName,
      }
    case 'openapi_qr':
      if (!state.openApiConfirmed) return { mode: 'skip' }
      return {
        mode: 'openapi_qr',
        pending_credential_id: state.openApiConfirmed.pendingCredentialId,
        display_name: displayName,
      }
    case 'cookie':
      return {
        mode: 'cookie',
        cookie: state.cookieText.trim(),
        client_app: state.cookieClientApp,
        display_name: displayName,
      }
    case 'openapi_token':
      return {
        mode: 'openapi_token',
        access_token: state.openApiAccessToken.trim(),
        refresh_token: state.openApiRefreshToken.trim() || undefined,
        client_id: state.openApiClientId.trim() || undefined,
        display_name: displayName,
      }
    case 'skip':
      return { mode: 'skip' }
  }
}

function isAbortError(err: unknown, signal: AbortSignal): boolean {
  return (
    signal.aborted ||
    (err instanceof DOMException && err.name === 'AbortError') ||
    (err instanceof Error && err.name === 'AbortError')
  )
}

function sleepWithAbort(ms: number, signal: AbortSignal): Promise<void> {
  return new Promise((resolve) => {
    if (signal.aborted) {
      resolve()
      return
    }
    const onAbort = () => {
      window.clearTimeout(timer)
      resolve()
    }
    const timer = window.setTimeout(() => {
      signal.removeEventListener('abort', onAbort)
      resolve()
    }, ms)
    signal.addEventListener('abort', onAbort, { once: true })
  })
}

async function runQrLongPollLoop({
  signal,
  pollFn,
  onStatus,
  onConfirmed,
  onError,
  fallbackError,
}: {
  signal: AbortSignal
  pollFn: (signal: AbortSignal) => Promise<QrPollResponse>
  onStatus: (status: QrPollResponse['status']) => void
  onConfirmed: (res: QrPollResponse) => void
  onError: (message: string) => void
  fallbackError: string
}) {
  while (!signal.aborted) {
    try {
      const res = await pollFn(signal)
      if (signal.aborted) return
      onStatus(res.status)
      if (res.status === 'confirmed' && res.pending_credential_id) {
        onConfirmed(res)
        return
      }
      if (res.status === 'cancelled' || res.status === 'expired') {
        return
      }
      await sleepWithAbort(350, signal)
    } catch (err) {
      if (isAbortError(err, signal)) return
      onError(errorText(err, fallbackError))
      return
    }
  }
}

export function P115BindPanel({
  mode,
  allowSkip = false,
  clientOptions,
  existingAccounts = [],
  value,
  onChange,
}: {
  mode: 'wizard' | 'console'
  allowSkip?: boolean
  clientOptions: P115ClientOption[]
  existingAccounts?: StorageAccountSummary[]
  value: P115BindState
  onChange: (next: P115BindState) => void
}) {
  const [cookieQrSession, setCookieQrSession] = useState<{
    sessionId: string
    qrcodeUrl: string
    ssoent: string
  } | null>(null)
  const [cookieQrStatus, setCookieQrStatus] = useState<
    'idle' | 'waiting' | 'scanned' | 'confirmed' | 'cancelled' | 'expired'
  >('idle')
  const [cookieQrError, setCookieQrError] = useState<string | null>(null)

  const [openQrSession, setOpenQrSession] = useState<{
    sessionId: string
    qrcodeUrl: string
  } | null>(null)
  const [openQrStatus, setOpenQrStatus] = useState<
    'idle' | 'waiting' | 'scanned' | 'confirmed' | 'cancelled' | 'expired'
  >('idle')
  const [openQrError, setOpenQrError] = useState<string | null>(null)

  const latestValueRef = useRef(value)
  const latestOnChangeRef = useRef(onChange)
  useEffect(() => {
    latestValueRef.current = value
    latestOnChangeRef.current = onChange
  }, [value, onChange])

  const startCookieQrMutation = useMutation({
    mutationFn: (app: string) =>
      mode === 'wizard' ? startP115Qr(app) : startConsole115Qr(app),
    onSuccess: (data) => {
      setCookieQrError(null)
      onChange({ ...value, qrConfirmed: null })
      setCookieQrSession({
        sessionId: data.session_id,
        qrcodeUrl: data.qrcode_url,
        ssoent: data.ssoent ?? '',
      })
      setCookieQrStatus('waiting')
    },
    onError: (err) => {
      setCookieQrError(errorText(err, '获取 115 二维码失败'))
    },
  })

  const startOpenQrMutation = useMutation({
    mutationFn: (clientId: string) =>
      mode === 'wizard' ? startWizardOpenApiQr(clientId) : startConsoleOpenApiQr(clientId),
    onSuccess: (data) => {
      setOpenQrError(null)
      onChange({ ...value, openApiConfirmed: null })
      setOpenQrSession({
        sessionId: data.session_id,
        qrcodeUrl: data.qrcode_url,
      })
      setOpenQrStatus('waiting')
    },
    onError: (err) => {
      setOpenQrError(errorText(err, '发起 OpenAPI 扫码失败'))
    },
  })

  const isPollingCookieQr =
    value.tab === 'qr' &&
    Boolean(cookieQrSession) &&
    (cookieQrStatus === 'waiting' || cookieQrStatus === 'scanned')
  const isPollingOpenQr =
    value.tab === 'openapi_qr' &&
    Boolean(openQrSession) &&
    (openQrStatus === 'waiting' || openQrStatus === 'scanned')

  // Poll Cookie QR sequentially to match 115 ~30s long-polling without stacking in-flight requests
  useEffect(() => {
    if (!isPollingCookieQr || !cookieQrSession) return
    const controller = new AbortController()
    void runQrLongPollLoop({
      signal: controller.signal,
      pollFn: (signal) =>
        mode === 'wizard'
          ? pollP115Qr(cookieQrSession.sessionId, signal)
          : pollConsole115Qr(cookieQrSession.sessionId, signal),
      onStatus: setCookieQrStatus,
      onConfirmed: (res) => {
        latestOnChangeRef.current({
          ...latestValueRef.current,
          qrConfirmed: {
            pendingCredentialId: res.pending_credential_id ?? '',
            uid: res.p115_uid ?? '',
            userName: res.p115_user_name ?? '115 用户',
            ssoent: res.ssoent ?? cookieQrSession.ssoent,
          },
        })
      },
      onError: (msg) => {
        setCookieQrError(msg)
        setCookieQrStatus('idle')
      },
      fallbackError: '轮询扫码状态失败',
    })
    return () => controller.abort()
  }, [isPollingCookieQr, cookieQrSession, mode])

  // Poll OpenAPI QR sequentially
  useEffect(() => {
    if (!isPollingOpenQr || !openQrSession) return
    const controller = new AbortController()
    void runQrLongPollLoop({
      signal: controller.signal,
      pollFn: (signal) =>
        mode === 'wizard'
          ? pollWizardOpenApiQr(openQrSession.sessionId, signal)
          : pollConsoleOpenApiQr(openQrSession.sessionId, signal),
      onStatus: setOpenQrStatus,
      onConfirmed: (res) => {
        latestOnChangeRef.current({
          ...latestValueRef.current,
          openApiConfirmed: {
            pendingCredentialId: res.pending_credential_id ?? '',
            uid: res.p115_uid ?? '',
            userName: res.p115_user_name ?? '115 OpenAPI 用户',
          },
        })
      },
      onError: (msg) => {
        setOpenQrError(msg)
        setOpenQrStatus('idle')
      },
      fallbackError: '轮询 OpenAPI 授权失败',
    })
    return () => controller.abort()
  }, [isPollingOpenQr, openQrSession, mode])

  const tabs: { id: P115AuthTab; label: string }[] = [
    { id: 'qr', label: '18 端扫码登录' },
    { id: 'openapi_qr', label: 'OpenAPI 扫码授权' },
    { id: 'cookie', label: '粘贴 Cookie' },
    { id: 'openapi_token', label: 'OpenAPI Token' },
    ...(allowSkip ? [{ id: 'skip' as const, label: '暂不配置' }] : []),
  ]

  const occupiedBySsoent = new Map<string, StorageAccountSummary[]>()
  for (const acct of existingAccounts) {
    if (acct.driver_type === 'p115' && acct.enabled && acct.p115_ssoent && acct.p115_ssoent !== 'OPENAPI') {
      const list = occupiedBySsoent.get(acct.p115_ssoent) ?? []
      list.push(acct)
      occupiedBySsoent.set(acct.p115_ssoent, list)
    }
  }
  const confirmedCollision = value.qrConfirmed
    ? (occupiedBySsoent.get(value.qrConfirmed.ssoent) ?? []).find(
        (acct) => acct.p115_uid && acct.p115_uid === value.qrConfirmed?.uid,
      )
    : undefined

  const selectOptions = clientOptions.map((o) => ({
    value: o.app,
    label: o.label,
    badge: o.ssoent,
    description: occupiedBySsoent.has(o.ssoent) ? `已占用 · ${o.description}` : o.description,
    group: o.group,
  }))
  const recommendedApps = clientOptions.filter((o) => o.recommended)
  const selectedQrOption = clientOptions.find((o) => o.app === value.qrClientApp)

  function handleSelectQrClientApp(nextApp: string) {
    const changed = nextApp !== value.qrClientApp
    onChange({
      ...value,
      qrClientApp: nextApp,
      qrConfirmed: changed ? null : value.qrConfirmed,
    })
    if (changed) {
      setCookieQrSession(null)
      setCookieQrStatus('idle')
      setCookieQrError(null)
    }
  }

  return (
    <div className="min-w-0 space-y-4">
      <Segmented
        tabs
        label="授权方式"
        value={value.tab}
        onChange={(tab) => onChange({ ...value, tab })}
        options={tabs.map((tab) => ({ value: tab.id, label: tab.label }))}
      />

      {value.tab === 'qr' && (
        <div className="grid min-w-0 grid-cols-1 gap-5 md:grid-cols-[minmax(0,1.25fr)_minmax(0,1fr)]">
          <div className="min-w-0 space-y-3.5">
            <div>
              <p className="mb-2 text-xs font-medium" style={{ color: 'var(--mrd-text-secondary)' }}>
                推荐防顶号客户端快捷选择
              </p>
              <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
                {recommendedApps.map((opt) => {
                  const active = value.qrClientApp === opt.app
                  return (
                    <button
                      key={opt.app}
                      type="button"
                      onClick={() => handleSelectQrClientApp(opt.app)}
                      className="min-w-0 cursor-pointer rounded-xl border p-3 text-left transition-all"
                      style={{
                        backgroundColor: active ? 'var(--mrd-accent-soft)' : 'var(--mrd-bg-subtle)',
                        borderColor: active ? 'var(--mrd-accent)' : 'var(--mrd-border-subtle)',
                      }}
                    >
                      <div className="flex items-center justify-between gap-2">
                        <span className="truncate text-xs font-semibold">{opt.label}</span>
                        <span
                          className="shrink-0 font-mono text-[10px]"
                          style={{ color: 'var(--mrd-text-tertiary)' }}
                        >
                          {occupiedBySsoent.has(opt.ssoent) ? `已占用 · ${opt.ssoent}` : opt.ssoent}
                        </span>
                      </div>
                      <p
                        className="mt-1 line-clamp-2 text-[11px] leading-relaxed"
                        style={{ color: 'var(--mrd-text-secondary)' }}
                      >
                        {opt.description}
                      </p>
                    </button>
                  )
                })}
              </div>
            </div>

            <div>
              <label className="mb-1.5 block text-xs font-medium" style={{ color: 'var(--mrd-text-secondary)' }}>
                或从全部 18 种 115 终端中选择
              </label>
              <GlassSelect
                ariaLabel="选择 115 登录终端类型"
                value={value.qrClientApp}
                onChange={handleSelectQrClientApp}
                options={selectOptions}
              />
            </div>

            <div>
              <label className="mb-1.5 block text-xs font-medium" style={{ color: 'var(--mrd-text-secondary)' }}>
                账号备注名
              </label>
              <input
                type="text"
                value={value.displayName}
                onChange={(e) => onChange({ ...value, displayName: e.target.value })}
                placeholder="选填，例如：主力 115 收藏号"
                className="mrd-input text-xs"
              />
            </div>
          </div>

          <div
            className="flex min-h-[260px] flex-col items-center justify-center rounded-2xl border p-5 text-center"
            style={{
              backgroundColor: 'var(--mrd-bg-subtle)',
              borderColor: 'var(--mrd-border-subtle)',
            }}
          >
            {value.qrConfirmed ? (
              <motion.div
                initial={{ scale: 0.92, opacity: 0 }}
                animate={{ scale: 1, opacity: 1 }}
                className="space-y-2"
              >
                <div
                  className="mx-auto flex h-12 w-12 items-center justify-center rounded-full text-white"
                  style={{ backgroundColor: 'var(--mrd-success)' }}
                >
                  <CheckIcon size={24} />
                </div>
                <p className="text-sm font-semibold">扫码登录已确认</p>
                <p className="text-xs" style={{ color: 'var(--mrd-text-secondary)' }}>
                  {value.qrConfirmed.userName} · UID {value.qrConfirmed.uid}
                </p>
                {confirmedCollision && (
                  <p className="rounded-xl px-3 py-2 text-[11px] leading-relaxed" style={{ backgroundColor: 'var(--mrd-warning-soft)', color: 'var(--mrd-warning)' }}>
                    UID {value.qrConfirmed.uid} 已绑定过 {value.qrConfirmed.ssoent} 通道（{confirmedCollision.display_name}）。保存后会用这次登录替换该账号的凭据，媒体库和账号设置保持不变。
                  </p>
                )}
                <button
                  type="button"
                  onClick={() => startCookieQrMutation.mutate(value.qrClientApp)}
                  className="mt-2 cursor-pointer text-xs font-medium underline"
                  style={{ color: 'var(--mrd-accent)' }}
                >
                  重新扫码更换账号
                </button>
              </motion.div>
            ) : cookieQrSession && (cookieQrStatus === 'waiting' || cookieQrStatus === 'scanned') ? (
              <div className="space-y-2.5">
                <QrCodeSvg value={cookieQrSession.qrcodeUrl} size={168} />
                <p className="text-xs font-medium">
                  {cookieQrStatus === 'scanned'
                    ? '已扫描！请在手机 115 App 点击确认登录'
                    : '请打开手机 115 App 扫一扫'}
                </p>
                <p className="text-[11px]" style={{ color: 'var(--mrd-text-tertiary)' }}>
                  目标终端：{selectedQrOption?.label ?? value.qrClientApp}
                </p>
                <button
                  type="button"
                  onClick={() => startCookieQrMutation.mutate(value.qrClientApp)}
                  disabled={startCookieQrMutation.isPending}
                  className="inline-flex cursor-pointer items-center gap-1 text-xs disabled:opacity-60"
                  style={{ color: 'var(--mrd-accent)' }}
                >
                  <RefreshIcon size={13} />
                  <span>{startCookieQrMutation.isPending ? '正在刷新…' : '刷新二维码'}</span>
                </button>
              </div>
            ) : (
              <div className="space-y-3">
                <div
                  className="mx-auto flex h-12 w-12 items-center justify-center rounded-2xl"
                  style={{ backgroundColor: 'var(--mrd-accent-soft)', color: 'var(--mrd-accent)' }}
                >
                  <QrCodeIcon size={24} />
                </div>
                <p className="text-xs leading-relaxed" style={{ color: 'var(--mrd-text-secondary)' }}>
                  {cookieQrStatus === 'expired' || cookieQrStatus === 'cancelled'
                    ? '二维码已失效，请重新生成'
                    : '直连 115 官方 qrcodeapi 生成独立设备扫码二维码'}
                </p>
                <Button
                  variant="primary"
                  onClick={() => startCookieQrMutation.mutate(value.qrClientApp)}
                  disabled={startCookieQrMutation.isPending}
                >
                  {startCookieQrMutation.isPending ? '正在生成二维码…' : '生成 115 登录二维码'}
                </Button>
              </div>
            )}

            {cookieQrError && (
              <p className="mt-3 text-xs" style={{ color: 'var(--mrd-danger)' }}>
                {cookieQrError}
              </p>
            )}
          </div>
        </div>
      )}

      {value.tab === 'openapi_qr' && (
        <div className="grid min-w-0 grid-cols-1 gap-5 md:grid-cols-[minmax(0,1.25fr)_minmax(0,1fr)]">
          <div className="min-w-0 space-y-3.5">
            <div
              className="rounded-2xl border p-4 text-xs leading-relaxed"
              style={{
                backgroundColor: 'var(--mrd-bg-subtle)',
                borderColor: 'var(--mrd-border-subtle)',
                color: 'var(--mrd-text-secondary)',
              }}
            >
              使用 115 官方开放平台 OAuth2 PKCE 授权，获取标准 <code className="font-mono">access_token</code>{' '}
              与自动续期 <code className="font-mono">refresh_token</code>，可作为主号通道或 Cookie 405 冷却时的兜底通道。
            </div>
            <div>
              <label className="mb-1.5 block text-xs font-medium" style={{ color: 'var(--mrd-text-secondary)' }}>
                开放平台 AppID
              </label>
              <input
                type="text"
                value={value.openApiClientId}
                onChange={(e) => onChange({ ...value, openApiClientId: e.target.value })}
                placeholder="输入你在 115 开放平台申请的 AppID"
                className="mrd-input font-mono text-xs"
              />
            </div>
            <div>
              <label className="mb-1.5 block text-xs font-medium" style={{ color: 'var(--mrd-text-secondary)' }}>
                账号备注名
              </label>
              <input
                type="text"
                value={value.displayName}
                onChange={(e) => onChange({ ...value, displayName: e.target.value })}
                placeholder="选填，例如：115 OpenAPI 官方通道"
                className="mrd-input text-xs"
              />
            </div>
          </div>

          <div
            className="flex min-h-[240px] flex-col items-center justify-center rounded-2xl border p-5 text-center"
            style={{
              backgroundColor: 'var(--mrd-bg-subtle)',
              borderColor: 'var(--mrd-border-subtle)',
            }}
          >
            {value.openApiConfirmed ? (
              <div className="space-y-2">
                <div
                  className="mx-auto flex h-12 w-12 items-center justify-center rounded-full text-white"
                  style={{ backgroundColor: 'var(--mrd-success)' }}
                >
                  <CheckIcon size={24} />
                </div>
                <p className="text-sm font-semibold">OpenAPI 授权成功</p>
                <p className="text-xs" style={{ color: 'var(--mrd-text-secondary)' }}>
                  {value.openApiConfirmed.userName}
                  {value.openApiConfirmed.uid ? ` · UID ${value.openApiConfirmed.uid}` : ''}
                </p>
                <button
                  type="button"
                  onClick={() => startOpenQrMutation.mutate(value.openApiClientId)}
                  className="cursor-pointer text-xs font-medium underline"
                  style={{ color: 'var(--mrd-accent)' }}
                >
                  重新授权
                </button>
              </div>
            ) : openQrSession && (openQrStatus === 'waiting' || openQrStatus === 'scanned') ? (
              <div className="space-y-3">
                <QrCodeSvg value={openQrSession.qrcodeUrl} size={168} />
                <p className="text-xs font-medium">
                  {openQrStatus === 'scanned'
                    ? '已扫描，请在手机 115 App 确认开放平台授权'
                    : '请用手机 115 App 扫描 OpenAPI 授权码'}
                </p>
                <button
                  type="button"
                  onClick={() => startOpenQrMutation.mutate(value.openApiClientId)}
                  className="inline-flex cursor-pointer items-center gap-1 text-xs"
                  style={{ color: 'var(--mrd-accent)' }}
                >
                  <RefreshIcon size={13} />
                  <span>刷新二维码</span>
                </button>
              </div>
            ) : (
              <div className="space-y-3">
                <div
                  className="mx-auto flex h-12 w-12 items-center justify-center rounded-2xl"
                  style={{ backgroundColor: 'var(--mrd-accent-soft)', color: 'var(--mrd-accent)' }}
                >
                  <KeyIcon size={22} />
                </div>
                <p className="text-xs" style={{ color: 'var(--mrd-text-secondary)' }}>
                  填写 AppID 后点击下方按钮发起 PKCE 扫码授权
                </p>
                <Button
                  variant="primary"
                  onClick={() => startOpenQrMutation.mutate(value.openApiClientId)}
                  disabled={startOpenQrMutation.isPending || !value.openApiClientId.trim()}
                >
                  {startOpenQrMutation.isPending ? '正在请求授权码…' : '生成 OpenAPI 授权二维码'}
                </Button>
              </div>
            )}

            {openQrError && (
              <p className="mt-3 text-xs" style={{ color: 'var(--mrd-danger)' }}>
                {openQrError}
              </p>
            )}
          </div>
        </div>
      )}

      {value.tab === 'cookie' && (
        <div
          className="space-y-3.5 rounded-2xl border p-4 sm:p-5"
          style={{
            backgroundColor: 'var(--mrd-bg-subtle)',
            borderColor: 'var(--mrd-border-subtle)',
          }}
        >
          <div className="grid gap-3 sm:grid-cols-2">
            <div>
              <label className="mb-1.5 block text-xs font-medium" style={{ color: 'var(--mrd-text-secondary)' }}>
                账号备注名
              </label>
              <input
                type="text"
                value={value.displayName}
                onChange={(e) => onChange({ ...value, displayName: e.target.value })}
                placeholder="选填，例如：主号 Cookie"
                className="mrd-input text-xs"
              />
            </div>
            <div>
              <label className="mb-1.5 block text-xs font-medium" style={{ color: 'var(--mrd-text-secondary)' }}>
                对应客户端类型
              </label>
              <GlassSelect
                ariaLabel="选择 Cookie 对应客户端类型"
                value={value.cookieClientApp}
                onChange={(nextApp) => onChange({ ...value, cookieClientApp: nextApp })}
                options={selectOptions}
              />
            </div>
          </div>
          <div>
            <label className="mb-1.5 block text-xs font-medium" style={{ color: 'var(--mrd-text-secondary)' }}>
              115 Cookie 字符串
            </label>
            <textarea
              rows={3}
              value={value.cookieText}
              onChange={(e) => onChange({ ...value, cookieText: e.target.value })}
              placeholder="至少包含 UID=...; CID=...; SEID=..."
              spellCheck={false}
              className="mrd-input font-mono text-xs"
            />
          </div>
        </div>
      )}

      {value.tab === 'openapi_token' && (
        <div
          className="space-y-3.5 rounded-2xl border p-4 sm:p-5"
          style={{
            backgroundColor: 'var(--mrd-bg-subtle)',
            borderColor: 'var(--mrd-border-subtle)',
          }}
        >
          <div className="grid gap-3 sm:grid-cols-2">
            <div>
              <label className="mb-1.5 block text-xs font-medium" style={{ color: 'var(--mrd-text-secondary)' }}>
                账号备注名
              </label>
              <input
                type="text"
                value={value.displayName}
                onChange={(e) => onChange({ ...value, displayName: e.target.value })}
                placeholder="选填，例如：OpenAPI 令牌账号"
                className="mrd-input text-xs"
              />
            </div>
            <div>
              <label className="mb-1.5 block text-xs font-medium" style={{ color: 'var(--mrd-text-secondary)' }}>
                AppID
              </label>
              <input
                type="text"
                value={value.openApiClientId}
                onChange={(e) => onChange({ ...value, openApiClientId: e.target.value })}
                placeholder="选填，用于后续刷新令牌"
                className="mrd-input font-mono text-xs"
              />
            </div>
          </div>
          <div>
            <label className="mb-1.5 block text-xs font-medium" style={{ color: 'var(--mrd-text-secondary)' }}>
              Access Token
            </label>
            <textarea
              rows={2}
              value={value.openApiAccessToken}
              onChange={(e) => onChange({ ...value, openApiAccessToken: e.target.value })}
              placeholder="必填，粘贴 115 OpenAPI Access Token"
              spellCheck={false}
              className="mrd-input font-mono text-xs"
            />
          </div>
          <div>
            <label className="mb-1.5 block text-xs font-medium" style={{ color: 'var(--mrd-text-secondary)' }}>
              Refresh Token
            </label>
            <input
              type="text"
              value={value.openApiRefreshToken}
              onChange={(e) => onChange({ ...value, openApiRefreshToken: e.target.value })}
              placeholder="选填，填写后支持自动续期"
              spellCheck={false}
              className="mrd-input font-mono text-xs"
            />
          </div>
        </div>
      )}

      {value.tab === 'skip' && (
        <div
          className="rounded-2xl border p-5 text-xs leading-relaxed"
          style={{
            backgroundColor: 'var(--mrd-bg-subtle)',
            borderColor: 'var(--mrd-border-subtle)',
            color: 'var(--mrd-text-secondary)',
          }}
        >
          可以先跳过 115 绑定完成初始化，进入控制台后再去左侧「网盘号池管理」页面随时补充扫码或 OpenAPI 授权。
        </div>
      )}
    </div>
  )
}
