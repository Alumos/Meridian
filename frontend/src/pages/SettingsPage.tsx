import { useEffect, useState, type ReactNode } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { AppShell } from '../components/AppShell'
import { Button } from '../components/Button'
import { ConfirmDialog } from '../components/Dialog'
import { ConfigBackupCard } from '../components/ConfigBackupCard'
import { GlassSelect } from '../components/GlassSelect'
import { FolderIcon, KeyIcon, RefreshIcon } from '../components/Icons'
import { PathPickerModal } from '../components/PathPickerModal'
import { Segmented } from '../components/Segmented'
import { Switch } from '../components/Switch'
import { errorText } from '../lib/format'
import {
  applyUpdate,
  downloadSubtitles,
  formatBytes,
  fetchAiModels,
  fetchAiSettings,
  fetchBrandingSettings,
  fetchOverview,
  fetchProxySettings,
  fetchTranscodeSettings,
  fetchRatingSettings,
  fetchScraperSettings,
  fetchStoragePaths,
  fetchSystemHealth,
  fetchUpdateNotes,
  fetchUpdateStatus,
  restartServer,
  syncStrmExports,
  testAiConnection,
  testProxySettings,
  testScraperConnection,
  updateAiSettings,
  updateBrandingSettings,
  updateProxySettings,
  updateTranscodeSettings,
  updateRatingSettings,
  updateScraperSettings,
  updateStoragePaths,
  type AiReasoningEffort,
  type OverviewSecret,
  type ReleaseNotes,
  type SessionUserInfo,
  type StoragePathsConfig,
  type TranscodeSettings,
  type TranscodeSettingsResponse,
} from '../lib/api'
import { isNear, roundTrip } from '../lib/nearby'

const REASONING_EFFORT_OPTIONS: { value: AiReasoningEffort; label: string }[] = [
  { value: 'default', label: '默认' },
  { value: 'none', label: '关闭' },
  { value: 'minimal', label: '极简' },
  { value: 'low', label: '低' },
  { value: 'medium', label: '中' },
  { value: 'high', label: '高' },
]

type Notice = { kind: 'success' | 'error'; text: string }

type PathFieldKey = 'cache_images_dir' | 'local_media_dir' | 'strm_root_dir'

export function SettingsPage({ user }: { user: SessionUserInfo }) {
  const queryClient = useQueryClient()

  const overviewQuery = useQuery({
    queryKey: ['system', 'overview'],
    queryFn: fetchOverview,
  })
  const storagePathsQuery = useQuery({
    queryKey: ['settings', 'storage-paths'],
    queryFn: fetchStoragePaths,
  })
  const scraperQuery = useQuery({
    queryKey: ['settings', 'scraper'],
    queryFn: fetchScraperSettings,
  })
  const aiQuery = useQuery({
    queryKey: ['settings', 'ai-recognition'],
    queryFn: fetchAiSettings,
  })

  const [pathsDraft, setPathsDraft] = useState<StoragePathsConfig | null>(null)
  const [pickingField, setPickingField] = useState<PathFieldKey | null>(null)
  const [saveNotice, setSaveNotice] = useState<Notice | null>(null)

  const [scraperLang, setScraperLang] = useState('zh-CN')
  const [scraperBaseUrl, setScraperBaseUrl] = useState('')
  const [scraperImageBaseUrl, setScraperImageBaseUrl] = useState('')
  const [tmdbApiKeyInput, setTmdbApiKeyInput] = useState('')
  const [scraperNotice, setScraperNotice] = useState<Notice | null>(null)

  const [aiEnabled, setAiEnabled] = useState(false)
  const [aiAutoTranslate, setAiAutoTranslate] = useState(false)
  const [aiTranslateCast, setAiTranslateCast] = useState(true)
  const [aiBaseUrl, setAiBaseUrl] = useState('https://api.openai.com/v1')
  const [aiApiKeyInput, setAiApiKeyInput] = useState('')
  const [aiClearApiKey, setAiClearApiKey] = useState(false)
  const [aiModel, setAiModel] = useState('')
  const [aiReasoningEffort, setAiReasoningEffort] = useState<string>('default')
  const [aiMinConfidence, setAiMinConfidence] = useState('0.75')
  const [aiTimeoutSecs, setAiTimeoutSecs] = useState('45')
  const [discoveredModels, setDiscoveredModels] = useState<string[]>([])
  const [aiNotice, setAiNotice] = useState<Notice | null>(null)

  useEffect(() => {
    if (aiQuery.data?.config) {
      const cfg = aiQuery.data.config
      setAiEnabled(cfg.enabled)
      setAiAutoTranslate(Boolean(cfg.auto_translate_metadata))
      setAiTranslateCast(cfg.translate_cast_names ?? true)
      setAiBaseUrl(cfg.base_url || 'https://api.openai.com/v1')
      setAiModel(cfg.model || '')
      setAiReasoningEffort(cfg.reasoning_effort || 'default')
      setAiMinConfidence(String(cfg.min_confidence ?? 0.75))
      setAiTimeoutSecs(String(cfg.timeout_secs ?? 45))
    }
  }, [aiQuery.data])

  useEffect(() => {
    if (storagePathsQuery.data?.config) {
      setPathsDraft(storagePathsQuery.data.config)
    }
  }, [storagePathsQuery.data])

  useEffect(() => {
    if (scraperQuery.data?.config) {
      setScraperLang(scraperQuery.data.config.language || 'zh-CN')
      setScraperBaseUrl(scraperQuery.data.config.base_url ?? '')
      setScraperImageBaseUrl(scraperQuery.data.config.image_base_url ?? '')
    }
  }, [scraperQuery.data])

  const saveScraperMutation = useMutation({
    mutationFn: updateScraperSettings,
    onSuccess: async () => {
      setTmdbApiKeyInput('')
      setScraperNotice({ kind: 'success', text: '已保存' })
      await queryClient.invalidateQueries({ queryKey: ['settings', 'scraper'] })
      await queryClient.invalidateQueries({ queryKey: ['system', 'overview'] })
    },
    onError: (err) => {
      setScraperNotice({
        kind: 'error',
        text: errorText(err, '保存刮削器设置失败'),
      })
    },
  })

  const testScraperMutation = useMutation({
    mutationFn: testScraperConnection,
    onSuccess: (res) => {
      setScraperNotice({
        kind: 'success',
        text: res.sample_title ? `${res.message} · ${res.sample_title}` : res.message,
      })
    },
    onError: (err) => {
      setScraperNotice({
        kind: 'error',
        text: errorText(err, 'TMDb 连通测试失败'),
      })
    },
  })

  const fetchAiModelsMutation = useMutation({
    mutationFn: () =>
      fetchAiModels({
        base_url: aiBaseUrl.trim() || undefined,
        api_key: aiApiKeyInput.trim() || undefined,
      }),
    onSuccess: (res) => {
      setDiscoveredModels(res.models)
      if (!aiModel.trim() && res.models.length > 0) {
        setAiModel(res.models[0])
      }
      setAiNotice({
        kind: res.models.length > 0 ? 'success' : 'error',
        text: res.models.length > 0 ? `获取到 ${res.models.length} 个模型` : '接口未返回模型，请手动填写',
      })
    },
    onError: (err) => {
      setAiNotice({
        kind: 'error',
        text: errorText(err, '拉取模型列表失败'),
      })
    },
  })

  const testAiMutation = useMutation({
    mutationFn: () =>
      testAiConnection({
        base_url: aiBaseUrl.trim() || undefined,
        api_key: aiApiKeyInput.trim() || undefined,
        model: aiModel.trim() || undefined,
        reasoning_effort: aiReasoningEffort,
      }),
    onSuccess: (res) => {
      setAiNotice({
        kind: res.ok ? 'success' : 'error',
        text: `${res.message} · ${res.model} · ${res.latency_ms} ms${
          aiReasoningEffort !== 'default' && !res.reasoning_effort_applied ? ' · 不支持思考强度' : ''
        }`,
      })
    },
    onError: (err) => {
      setAiNotice({
        kind: 'error',
        text: errorText(err, 'AI 连通性测试失败'),
      })
    },
  })

  const saveAiMutation = useMutation({
    mutationFn: () => {
      const parsedConf = Number.parseFloat(aiMinConfidence)
      const safeConf = Number.isFinite(parsedConf) ? Math.min(0.99, Math.max(0.5, parsedConf)) : 0.75
      const parsedTimeout = Number.parseInt(aiTimeoutSecs, 10)
      const safeTimeout = Number.isFinite(parsedTimeout)
        ? Math.min(180, Math.max(5, parsedTimeout))
        : 45
      return updateAiSettings({
        enabled: aiEnabled,
        base_url: aiBaseUrl.trim() || 'https://api.openai.com/v1',
        model: aiModel.trim(),
        reasoning_effort: aiReasoningEffort,
        min_confidence: safeConf,
        timeout_secs: safeTimeout,
        auto_translate_metadata: aiAutoTranslate,
        translate_cast_names: aiTranslateCast,
        api_key: aiApiKeyInput.trim() || undefined,
        clear_api_key: aiClearApiKey,
      })
    },
    onSuccess: async () => {
      setAiApiKeyInput('')
      setAiClearApiKey(false)
      setAiNotice({ kind: 'success', text: '已保存' })
      await queryClient.invalidateQueries({ queryKey: ['settings', 'ai-recognition'] })
    },
    onError: (err) => {
      setAiNotice({
        kind: 'error',
        text: errorText(err, '保存 AI 辅助识别配置失败'),
      })
    },
  })

  const savePathsMutation = useMutation({
    mutationFn: updateStoragePaths,
    onSuccess: async (res) => {
      setPathsDraft(res.config)
      setSaveNotice({ kind: 'success', text: '已保存' })
      await queryClient.invalidateQueries({ queryKey: ['settings', 'storage-paths'] })
    },
    onError: (err) => {
      setSaveNotice({
        kind: 'error',
        text: errorText(err, '保存失败'),
      })
    },
  })

  const syncStrmMutation = useMutation({
    mutationFn: syncStrmExports,
    onSuccess: (res) => {
      setSaveNotice({
        kind: 'success',
        text:
          res.written_strm > 0 || res.written_nfo > 0
            ? `写入 ${res.written_strm} 个 .strm、${res.written_nfo} 个 .nfo`
            : res.scanned_files > 0
              ? `${res.scanned_files} 个片源均已是最新`
              : '暂无云盘片源',
      })
    },
    onError: (err) => {
      setSaveNotice({
        kind: 'error',
        text: errorText(err, '生成失败'),
      })
    },
  })

  const downloadSubtitlesMutation = useMutation({
    mutationFn: downloadSubtitles,
    onSuccess: () => setSaveNotice({ kind: 'success', text: '已开始，进度见任务记录' }),
    onError: (err) => setSaveNotice({ kind: 'error', text: errorText(err, '启动失败') }),
  })

  const overview = overviewQuery.data

  function updateDraftField<K extends keyof StoragePathsConfig>(key: K, val: StoragePathsConfig[K]) {
    setSaveNotice(null)
    setPathsDraft((prev) => (prev ? { ...prev, [key]: val } : prev))
  }


  const hasAiKey = Boolean(aiQuery.data?.api_key_configured)

  return (
    <AppShell user={user} title="系统与凭据库">
      <div className="max-w-4xl space-y-5">
        <UpdateCard />

        <BrandingCard />

        <SettingsCard
          title="存储与 STRM"
          notice={saveNotice}
          footer={
            pathsDraft ? (
              <>
                <Button
                  disabled={syncStrmMutation.isPending || !pathsDraft.strm_root_dir.trim()}
                  onClick={() => {
                    setSaveNotice(null)
                    syncStrmMutation.mutate()
                  }}
                >
                  <RefreshIcon size={13} className={syncStrmMutation.isPending ? 'animate-spin' : undefined} />
                  为已入库影片生成
                </Button>
                <Button
                  variant="primary"
                  disabled={savePathsMutation.isPending}
                  onClick={() => savePathsMutation.mutate(pathsDraft)}
                >
                  {savePathsMutation.isPending ? '保存中…' : '保存'}
                </Button>
              </>
            ) : null
          }
        >
          {pathsDraft ? (
            <>
              <SettingRow label="图片缓存">
                <PathInput
                  value={pathsDraft.cache_images_dir}
                  onChange={(v) => updateDraftField('cache_images_dir', v)}
                  onPick={() => setPickingField('cache_images_dir')}
                />
              </SettingRow>
              <SettingRow label="本地媒体">
                <PathInput
                  value={pathsDraft.local_media_dir}
                  onChange={(v) => updateDraftField('local_media_dir', v)}
                  onPick={() => setPickingField('local_media_dir')}
                />
              </SettingRow>
              <SettingRow label="STRM 目录">
                <PathInput
                  value={pathsDraft.strm_root_dir}
                  onChange={(v) => updateDraftField('strm_root_dir', v)}
                  onPick={() => setPickingField('strm_root_dir')}
                />
              </SettingRow>
              <SettingRow label="STRM 访问地址">
                <input
                  type="text"
                  value={pathsDraft.strm_base_url}
                  onChange={(e) => updateDraftField('strm_base_url', e.target.value)}
                  placeholder={window.location.origin}
                  className="mrd-input mrd-input-sm font-mono"
                />
              </SettingRow>
              <SwitchRow
                label="入库后下载字幕到本地"
                checked={pathsDraft.download_subtitles}
                onChange={(v) => updateDraftField('download_subtitles', v)}
              />
              <SettingRow label="已入库影片的字幕">
                <Button
                  disabled={downloadSubtitlesMutation.isPending}
                  onClick={() => {
                    setSaveNotice(null)
                    downloadSubtitlesMutation.mutate()
                  }}
                >
                  下载到本地
                </Button>
              </SettingRow>
              <SwitchRow
                label="整理时自动生成 STRM 与元数据"
                checked={pathsDraft.external_export_enabled}
                onChange={(v) => updateDraftField('external_export_enabled', v)}
              />
              {pathsDraft.external_export_enabled ? (
                <>
                  <SwitchRow
                    nested
                    label=".strm 播放文件"
                    checked={pathsDraft.export_strm}
                    onChange={(v) => updateDraftField('export_strm', v)}
                  />
                  <SwitchRow
                    nested
                    label=".nfo 元数据"
                    checked={pathsDraft.export_nfo}
                    onChange={(v) => updateDraftField('export_nfo', v)}
                  />
                  <SwitchRow
                    nested
                    label="伴生字幕"
                    checked={pathsDraft.export_subtitles}
                    onChange={(v) => updateDraftField('export_subtitles', v)}
                  />
                  <SwitchRow
                    nested
                    label="海报与剧照"
                    checked={pathsDraft.export_artwork}
                    onChange={(v) => updateDraftField('export_artwork', v)}
                  />
                </>
              ) : null}
            </>
          ) : (
            <SettingRow label="读取中…">
              <span />
            </SettingRow>
          )}
        </SettingsCard>

        <TranscodeCard />

        <ProxyCard />

        <SettingsCard
          title="TMDb 刮削"
          badges={
            <>
              <StatusDot ok={Boolean(scraperQuery.data?.tmdb_configured)} label="密钥" />
              <StatusDot ok={Boolean(scraperQuery.data?.ffprobe_available)} label="ffprobe" />
            </>
          }
          notice={scraperNotice}
          footer={
            <>
              <Button
                disabled={testScraperMutation.isPending || !scraperQuery.data?.tmdb_configured}
                onClick={() => {
                  setScraperNotice(null)
                  testScraperMutation.mutate()
                }}
              >
                {testScraperMutation.isPending ? '测试中…' : '测试连通'}
              </Button>
              <Button
                variant="primary"
                disabled={saveScraperMutation.isPending}
                onClick={() =>
                  saveScraperMutation.mutate({
                    language: scraperLang,
                    base_url: scraperBaseUrl.trim() || null,
                    image_base_url: scraperImageBaseUrl.trim() || null,
                    tmdb_api_key: tmdbApiKeyInput.trim() || null,
                  })
                }
              >
                {saveScraperMutation.isPending ? '保存中…' : '保存'}
              </Button>
            </>
          }
        >
          <SettingRow label="API Key / Token">
            <input
              type="password"
              autoComplete="off"
              value={tmdbApiKeyInput}
              onChange={(e) => {
                setScraperNotice(null)
                setTmdbApiKeyInput(e.target.value)
              }}
              placeholder={scraperQuery.data?.tmdb_configured ? '已保存，留空不变' : 'v3 Key 或 v4 Token'}
              className="mrd-input mrd-input-sm font-mono"
            />
          </SettingRow>
          <SettingRow label="元数据语言">
            <div className="max-w-56">
              <GlassSelect
                  size="sm"
                ariaLabel="刮削元数据语言"
                value={scraperLang}
                onChange={(v) => {
                  setScraperNotice(null)
                  setScraperLang(v)
                }}
                options={[
                  { value: 'zh-CN', label: '简体中文' },
                  { value: 'zh-TW', label: '繁体中文' },
                  { value: 'en-US', label: 'English' },
                  { value: 'ja-JP', label: '日本語' },
                ]}
              />
            </div>
          </SettingRow>
          <SettingRow label="API 地址">
            <input
              type="text"
              value={scraperBaseUrl}
              onChange={(e) => {
                setScraperNotice(null)
                setScraperBaseUrl(e.target.value)
              }}
              placeholder="https://api.themoviedb.org/3"
              className="mrd-input mrd-input-sm font-mono"
            />
          </SettingRow>
          <SettingRow label="图片 CDN">
            <input
              type="text"
              value={scraperImageBaseUrl}
              onChange={(e) => {
                setScraperNotice(null)
                setScraperImageBaseUrl(e.target.value)
              }}
              placeholder="https://image.tmdb.org/t/p"
              className="mrd-input mrd-input-sm font-mono"
            />
          </SettingRow>
        </SettingsCard>

        <RatingsCard />

        <SettingsCard
          title="AI 助手"
          badges={<StatusDot ok={hasAiKey} label="API Key" />}
          notice={aiNotice}
          footer={
            <>
              <Button
                disabled={testAiMutation.isPending || (!aiApiKeyInput.trim() && !hasAiKey)}
                onClick={() => {
                  setAiNotice(null)
                  testAiMutation.mutate()
                }}
              >
                {testAiMutation.isPending ? '测试中…' : '测试连通'}
              </Button>
              <Button
                variant="primary"
                disabled={saveAiMutation.isPending}
                onClick={() => {
                  setAiNotice(null)
                  saveAiMutation.mutate()
                }}
              >
                {saveAiMutation.isPending ? '保存中…' : '保存'}
              </Button>
            </>
          }
        >
          <SwitchRow label="疑难片名自动 AI 识别" checked={aiEnabled} onChange={setAiEnabled} />
          <SwitchRow label="缺少中文元数据时自动翻译" checked={aiAutoTranslate} onChange={setAiAutoTranslate} />
          <SwitchRow
            nested
            label="翻译演职员姓名"
            checked={aiTranslateCast}
            disabled={!aiAutoTranslate}
            onChange={setAiTranslateCast}
          />
          <SettingRow label="接口地址">
            <input
              type="text"
              value={aiBaseUrl}
              onChange={(e) => setAiBaseUrl(e.target.value)}
              placeholder="https://api.openai.com/v1"
              className="mrd-input mrd-input-sm font-mono"
            />
          </SettingRow>
          <SettingRow label="API Key">
            <div className="flex gap-1.5">
              <input
                type="password"
                autoComplete="off"
                value={aiApiKeyInput}
                disabled={aiClearApiKey}
                onChange={(e) => {
                  setAiApiKeyInput(e.target.value)
                  if (e.target.value.trim()) setAiClearApiKey(false)
                }}
                placeholder={aiClearApiKey ? '保存时清除' : hasAiKey ? '已保存，留空不变' : 'sk-...'}
                className="mrd-input mrd-input-sm min-w-0 flex-1 font-mono disabled:opacity-50"
              />
              {hasAiKey ? (
                <Button
                  variant={aiClearApiKey ? 'danger-soft' : 'soft'}
                  onClick={() => {
                    setAiClearApiKey(!aiClearApiKey)
                    setAiApiKeyInput('')
                  }}
                >
                  {aiClearApiKey ? '撤销清除' : '清除'}
                </Button>
              ) : null}
            </div>
          </SettingRow>
          <SettingRow label="模型">
            <div className="flex gap-1.5">
              <input
                type="text"
                value={aiModel}
                onChange={(e) => setAiModel(e.target.value)}
                placeholder="gpt-5-mini"
                className="mrd-input mrd-input-sm min-w-0 flex-1 font-mono"
              />
              <Button
                disabled={fetchAiModelsMutation.isPending || (!aiApiKeyInput.trim() && !hasAiKey)}
                onClick={() => {
                  setAiNotice(null)
                  fetchAiModelsMutation.mutate()
                }}
              >
                <RefreshIcon size={13} className={fetchAiModelsMutation.isPending ? 'animate-spin' : undefined} />
                获取
              </Button>
            </div>
            {discoveredModels.length > 0 ? (
              <div className="mt-2">
                <GlassSelect
                  size="sm"
                  ariaLabel="已获取的模型"
                  value={discoveredModels.includes(aiModel) ? aiModel : discoveredModels[0]}
                  onChange={setAiModel}
                  options={discoveredModels.map((id) => ({ value: id, label: id }))}
                />
              </div>
            ) : null}
          </SettingRow>
          <SettingRow label="思考强度">
            <div className="max-w-56">
              <GlassSelect
                  size="sm"
                ariaLabel="AI 思考强度"
                value={aiReasoningEffort}
                onChange={setAiReasoningEffort}
                options={REASONING_EFFORT_OPTIONS}
              />
            </div>
          </SettingRow>
          <SettingRow label="最低置信度">
            <div className="w-28">
              <input
                type="number"
                step="0.05"
                min="0.50"
                max="0.99"
                value={aiMinConfidence}
                onChange={(e) => setAiMinConfidence(e.target.value)}
                className="mrd-input mrd-input-sm font-mono"
              />
            </div>
          </SettingRow>
          <SettingRow label="超时（秒）">
            <div className="w-28">
              <input
                type="number"
                step="5"
                min="5"
                max="180"
                value={aiTimeoutSecs}
                onChange={(e) => setAiTimeoutSecs(e.target.value)}
                className="mrd-input mrd-input-sm font-mono"
              />
            </div>
          </SettingRow>
        </SettingsCard>

        <ConfigBackupCard />

        <SettingsCard title="凭据库" badges={<span className="font-mono">AES-256-GCM</span>}>
          {(overview?.secrets ?? []).length === 0 ? (
            <SettingRow label="暂无托管凭据">
              <span />
            </SettingRow>
          ) : (
            SECRET_GROUPS.map(({ value, label }) => {
              const owners = secretsByOwner(overview?.secrets ?? [], value)
              return owners.length > 0 ? (
                <div key={value} className="grid gap-x-6 gap-y-2 px-5 py-3.5 sm:grid-cols-[7.5rem_minmax(0,1fr)]">
                  <span className="text-[13px] font-medium sm:pt-1.5">{label}</span>
                  <div className="grid gap-x-6 gap-y-3 sm:grid-cols-2">
                    {owners.map(([owner, items]) => (
                      <div key={owner} className="min-w-0">
                        <p className="truncate text-xs" style={{ color: 'var(--mrd-text-secondary)' }}>
                          {owner}
                        </p>
                        <div className="mt-1 flex flex-wrap gap-1.5">
                          {items.map((s) => (
                            <span
                              key={s.id}
                              className="inline-flex max-w-full items-center gap-1.5 rounded-lg px-2 py-1 text-[11px]"
                              style={{ backgroundColor: 'var(--mrd-bg-subtle)' }}
                            >
                              <KeyIcon size={11} className="shrink-0" style={{ color: 'var(--mrd-accent)' }} />
                              <span className="truncate">{s.item}</span>
                            </span>
                          ))}
                        </div>
                      </div>
                    ))}
                  </div>
                </div>
              ) : null
            })
          )}
        </SettingsCard>
      </div>

      <PathPickerModal
        open={pickingField !== null}
        onClose={() => setPickingField(null)}
        sourceType="local"
        initialPath={pickingField && pathsDraft ? pathsDraft[pickingField] : undefined}
        title="选择本地目录"
        confirmLabel="应用此目录"
        onSelect={(choice) => {
          if (pickingField) {
            updateDraftField(pickingField, choice.path)
          }
        }}
      />
    </AppShell>
  )
}

const SECRET_GROUPS: { value: OverviewSecret['group']; label: string }[] = [
  { value: 'drive', label: '网盘账号' },
  { value: 'search', label: '搜索与下载' },
  { value: 'media', label: '影片信息' },
  { value: 'notify', label: '通知' },
  { value: 'other', label: '其他' },
]

/** The credentials of one group, kept together per account or plugin. */
function secretsByOwner(secrets: OverviewSecret[], group: OverviewSecret['group']) {
  const owners = new Map<string, OverviewSecret[]>()
  for (const s of secrets) {
    if (s.group === group) owners.set(s.owner, [...(owners.get(s.owner) ?? []), s])
  }
  return [...owners]
}

const UPDATE_POLL_MS = 3000
const UPDATE_TIMEOUT_MS = 10 * 60 * 1000
const RESTART_TIMEOUT_MS = 3 * 60 * 1000

function BrandingCard() {
  const queryClient = useQueryClient()
  const brandingQuery = useQuery({
    queryKey: ['settings', 'branding'],
    queryFn: fetchBrandingSettings,
  })
  const [cinemaName, setCinemaName] = useState('')
  const [embyServerName, setEmbyServerName] = useState('')
  const [notice, setNotice] = useState<Notice | null>(null)

  useEffect(() => {
    if (brandingQuery.data) {
      setCinemaName(brandingQuery.data.cinema_name)
      setEmbyServerName(brandingQuery.data.emby_server_name)
    }
  }, [brandingQuery.data])

  const saveMutation = useMutation({
    mutationFn: updateBrandingSettings,
    onSuccess: async (saved) => {
      setCinemaName(saved.cinema_name)
      setEmbyServerName(saved.emby_server_name)
      setNotice({ kind: 'success', text: '已保存' })
      await queryClient.invalidateQueries({ queryKey: ['settings', 'branding'] })
    },
    onError: (err) => {
      setNotice({ kind: 'error', text: errorText(err, '保存名称失败') })
    },
  })

  return (
    <SettingsCard
      title="影院与服务器名称"
      notice={notice}
      footer={
        <Button
          variant="primary"
          disabled={saveMutation.isPending || brandingQuery.isPending}
          onClick={() => {
            setNotice(null)
            saveMutation.mutate({
              cinema_name: cinemaName,
              emby_server_name: embyServerName,
            })
          }}
        >
          {saveMutation.isPending ? '保存中…' : '保存'}
        </Button>
      }
    >
      <SettingRow label="Web 影院名称">
        <input
          type="text"
          maxLength={64}
          value={cinemaName}
          onChange={(e) => {
            setNotice(null)
            setCinemaName(e.target.value)
          }}
          placeholder="Meridian 影院"
          className="mrd-input mrd-input-sm max-w-80"
        />
      </SettingRow>
      <SettingRow label="Emby 服务器名称">
        <input
          type="text"
          maxLength={64}
          value={embyServerName}
          onChange={(e) => {
            setNotice(null)
            setEmbyServerName(e.target.value)
          }}
          placeholder="Meridian"
          className="mrd-input mrd-input-sm max-w-80"
        />
      </SettingRow>
    </SettingsCard>
  )
}

function UpdateCard() {
  const queryClient = useQueryClient()
  const statusQuery = useQuery({
    queryKey: ['system', 'update'],
    queryFn: () => fetchUpdateStatus(),
    staleTime: 5 * 60 * 1000,
  })
  const [notice, setNotice] = useState<Notice | null>(null)
  const [confirming, setConfirming] = useState(false)
  const [updatingFrom, setUpdatingFrom] = useState<string | null>(null)

  const [askRestart, setAskRestart] = useState(false)
  const [restartingFrom, setRestartingFrom] = useState<string | null>(null)

  const restartMutation = useMutation({
    mutationFn: async () => {
      const { boot_id } = await fetchSystemHealth()
      await restartServer()
      return boot_id
    },
    onSuccess: (bootId) => {
      setRestartingFrom(bootId)
      setNotice({ kind: 'success', text: '正在重启，完成后会打开任务记录' })
    },
    onError: (err) => setNotice({ kind: 'error', text: errorText(err) }),
    onSettled: () => setAskRestart(false),
  })

  useEffect(() => {
    if (!restartingFrom) return
    const started = Date.now()
    const timer = window.setInterval(async () => {
      if (Date.now() - started > RESTART_TIMEOUT_MS) {
        window.clearInterval(timer)
        setRestartingFrom(null)
        setNotice({ kind: 'error', text: '服务没有自动恢复，请在 NAS 上启动容器，并确认它的重启策略是 unless-stopped' })
        return
      }
      try {
        const health = await fetchSystemHealth()
        if (health.boot_id !== restartingFrom) window.location.assign('/tasks')
      } catch {
        // The container is starting; keep polling.
      }
    }, UPDATE_POLL_MS)
    return () => window.clearInterval(timer)
  }, [restartingFrom])

  const checkMutation = useMutation({
    mutationFn: () => fetchUpdateStatus(true),
    onSuccess: (data) => {
      queryClient.setQueryData(['system', 'update'], data)
      setNotice(data.error ? { kind: 'error', text: data.error } : null)
    },
    onError: (err) => setNotice({ kind: 'error', text: errorText(err) }),
  })
  const applyMutation = useMutation({
    mutationFn: applyUpdate,
    onSuccess: (data) => {
      setUpdatingFrom(data.from)
      setNotice({ kind: 'success', text: '正在拉取新镜像并重启，完成后页面会自动刷新' })
    },
    onError: (err) => setNotice({ kind: 'error', text: errorText(err) }),
  })

  useEffect(() => {
    if (!confirming) return
    const timer = window.setTimeout(() => setConfirming(false), 5000)
    return () => window.clearTimeout(timer)
  }, [confirming])

  useEffect(() => {
    if (!updatingFrom) return
    const started = Date.now()
    const timer = window.setInterval(async () => {
      if (Date.now() - started > UPDATE_TIMEOUT_MS) {
        window.clearInterval(timer)
        setUpdatingFrom(null)
        setNotice({ kind: 'error', text: '等待超时，请在 NAS 上查看 updater 容器日志' })
        return
      }
      try {
        const health = await fetchSystemHealth()
        if (health.version !== updatingFrom) window.location.reload()
      } catch {
        // The container is being replaced; keep polling.
      }
    }, UPDATE_POLL_MS)
    return () => window.clearInterval(timer)
  }, [updatingFrom])

  const status = statusQuery.data
  const notesQuery = useQuery({
    queryKey: ['system', 'update', 'notes', status?.latest],
    queryFn: fetchUpdateNotes,
    enabled: status !== undefined,
    staleTime: 5 * 60 * 1000,
  })
  const notes = notesQuery.data ?? []
  const busy = checkMutation.isPending || applyMutation.isPending || updatingFrom !== null || restartingFrom !== null
  const showApply = Boolean(status?.update_available && status.can_apply)
  const blocked = status?.update_available && !status.can_apply ? status.blocked_reason : null

  let latest: ReactNode = <span style={{ color: 'var(--mrd-text-tertiary)' }}>—</span>
  if (status?.error) {
    latest = <span style={{ color: 'var(--mrd-danger)' }}>{status.error}</span>
  } else if (status?.update_available && status.latest) {
    latest = (
      <span className="font-mono" style={{ color: 'var(--mrd-accent)' }}>
        v{status.latest}
      </span>
    )
  } else if (status) {
    latest = <span style={{ color: 'var(--mrd-text-secondary)' }}>已是最新</span>
  }

  return (
    <SettingsCard
      title="版本"
      badges={status?.commit ? <span className="font-mono">{status.commit.slice(0, 7)}</span> : undefined}
      notice={notice}
      footer={
        <>
          <Button disabled={busy} onClick={() => setAskRestart(true)}>
            {restartingFrom ? '重启中…' : '重启服务'}
          </Button>
          <Button
            disabled={busy}
            onClick={() => {
              setNotice(null)
              checkMutation.mutate()
            }}
          >
            <RefreshIcon size={13} className={checkMutation.isPending ? 'animate-spin' : undefined} />
            检查更新
          </Button>
          {showApply ? (
            <Button
              variant="primary"
              disabled={busy}
              onClick={() => {
                if (!confirming) {
                  setConfirming(true)
                  return
                }
                setConfirming(false)
                setNotice(null)
                applyMutation.mutate()
              }}
            >
              {updatingFrom ? '更新中…' : confirming ? '确认更新并重启' : `更新到 v${status?.latest}`}
            </Button>
          ) : null}
        </>
      }
    >
      <SettingRow label="当前版本">
        <span className="font-mono text-[13px]">{status ? `v${status.current}` : '—'}</span>
      </SettingRow>
      <SettingRow label="最新版本">
        <span className="text-[13px]">{latest}</span>
        {blocked ? (
          <p className="mt-1 text-[12px]" style={{ color: 'var(--mrd-text-secondary)' }}>
            {blocked}
          </p>
        ) : null}
      </SettingRow>
      {notes.length > 0 ? (
        <div className="max-h-96 space-y-5 overflow-y-auto px-5 py-4">
          {notes.map((r) => (
            <ReleaseNotesView key={r.version} release={r} />
          ))}
        </div>
      ) : null}
      <ConfirmDialog
        open={askRestart}
        title="重启 Meridian？"
        confirmLabel={restartMutation.isPending ? '重启中…' : '重启'}
        pending={restartMutation.isPending}
        onClose={() => setAskRestart(false)}
        onConfirm={() => {
          setNotice(null)
          restartMutation.mutate()
        }}
      >
        正在播放的影片会中断。没做完的任务会保留，重启后在任务记录里选择继续或取消。
      </ConfirmDialog>
    </SettingsCard>
  )
}

function ReleaseNotesView({ release }: { release: ReleaseNotes }) {
  const groups = [
    { label: '新增', items: release.added, color: 'var(--mrd-accent)' },
    { label: '改进', items: release.improved, color: 'var(--mrd-success)' },
    { label: '修复', items: release.fixed, color: 'var(--mrd-warning)' },
  ].filter((g) => g.items.length > 0)
  return (
    <section>
      <h3 className="flex items-baseline gap-2">
        <span className="text-[13px] font-semibold">v{release.version} 更新内容</span>
        <span className="text-[11px]" style={{ color: 'var(--mrd-text-tertiary)' }}>
          {release.date}
        </span>
      </h3>
      <div className="mt-2 space-y-2.5">
        {groups.map((g) => (
          <div key={g.label} className="grid grid-cols-[2.5rem_minmax(0,1fr)] text-xs leading-relaxed">
            <span className="font-medium" style={{ color: g.color }}>
              {g.label}
            </span>
            <ul className="space-y-1">
              {g.items.map((item) => (
                <li key={item}>{item}</li>
              ))}
            </ul>
          </div>
        ))}
      </div>
    </section>
  )
}

function ProxyCard() {
  const queryClient = useQueryClient()
  const query = useQuery({ queryKey: ['settings', 'network-proxy'], queryFn: fetchProxySettings })
  const saved = query.data
  const [enabled, setEnabled] = useState(false)
  const [url, setUrl] = useState('')
  const [username, setUsername] = useState('')
  const [password, setPassword] = useState('')
  const [notice, setNotice] = useState<Notice | null>(null)

  useEffect(() => {
    if (!saved) return
    setEnabled(saved.enabled)
    setUrl(saved.url)
    setUsername(saved.username)
    setPassword('')
  }, [saved])

  const saveMutation = useMutation({
    mutationFn: updateProxySettings,
    onSuccess: (data) => {
      queryClient.setQueryData(['settings', 'network-proxy'], data)
      setNotice({ kind: 'success', text: data.enabled ? '已保存，代理立即生效' : '已保存，当前直连' })
    },
    onError: (err) => setNotice({ kind: 'error', text: errorText(err) }),
  })
  const testMutation = useMutation({
    mutationFn: testProxySettings,
    onSuccess: (data) =>
      setNotice({
        kind: 'success',
        text: `${data.via_proxy ? '经代理' : '直连'}访问 TMDb 正常 · ${data.elapsed_ms} ms`,
      }),
    onError: (err) => setNotice({ kind: 'error', text: errorText(err) }),
  })

  const dirty =
    !saved ||
    enabled !== saved.enabled ||
    url.trim() !== saved.url ||
    username.trim() !== saved.username ||
    password !== ''
  const edit = (apply: () => void) => {
    setNotice(null)
    apply()
  }

  return (
    <SettingsCard
      title="网络代理"
      badges={<StatusDot ok={Boolean(saved?.enabled)} label={saved?.enabled ? '已启用' : '直连'} />}
      notice={notice}
      footer={
        <>
          <Button
            disabled={dirty || testMutation.isPending}
            onClick={() => {
              setNotice(null)
              testMutation.mutate()
            }}
          >
            {testMutation.isPending ? '测试中…' : '测试连通'}
          </Button>
          <Button
            variant="primary"
            disabled={!dirty || saveMutation.isPending}
            onClick={() =>
              saveMutation.mutate({
                enabled,
                url: url.trim(),
                username: username.trim(),
                password: password || null,
              })
            }
          >
            {saveMutation.isPending ? '保存中…' : '保存'}
          </Button>
        </>
      }
    >
      <SwitchRow label="启用代理" checked={enabled} onChange={(v) => edit(() => setEnabled(v))} />
      <SettingRow label="代理地址">
        <input
          type="text"
          value={url}
          onChange={(e) => edit(() => setUrl(e.target.value))}
          placeholder="http://192.168.1.2:7890"
          className="mrd-input mrd-input-sm font-mono"
        />
      </SettingRow>
      <SettingRow label="用户名">
        <input
          type="text"
          autoComplete="off"
          value={username}
          onChange={(e) => edit(() => setUsername(e.target.value))}
          placeholder="可选"
          className="mrd-input mrd-input-sm font-mono"
        />
      </SettingRow>
      <SettingRow label="密码">
        <input
          type="password"
          autoComplete="new-password"
          value={password}
          onChange={(e) => edit(() => setPassword(e.target.value))}
          placeholder={saved?.password_configured ? '已保存，留空不变' : '可选'}
          className="mrd-input mrd-input-sm font-mono"
        />
      </SettingRow>
    </SettingsCard>
  )
}

function RatingsCard() {
  const queryClient = useQueryClient()
  const query = useQuery({ queryKey: ['settings', 'ratings'], queryFn: fetchRatingSettings })
  const configured = Boolean(query.data?.mdblist_configured)
  const [key, setKey] = useState('')
  const [notice, setNotice] = useState<Notice | null>(null)

  const save = useMutation({
    mutationFn: updateRatingSettings,
    onSuccess: (data) => {
      queryClient.setQueryData(['settings', 'ratings'], data)
      void queryClient.invalidateQueries({ queryKey: ['system', 'overview'] })
      void queryClient.invalidateQueries({ queryKey: ['cinema', 'ratings'] })
      setKey('')
      setNotice({ kind: 'success', text: data.mdblist_configured ? '密钥有效，已保存' : '已清除' })
    },
    onError: (err) => setNotice({ kind: 'error', text: errorText(err) }),
  })

  return (
    <SettingsCard
      title="烂番茄评分"
      badges={<StatusDot ok={configured} label="密钥" />}
      notice={notice}
      footer={
        <>
          {configured ? (
            <Button disabled={save.isPending} onClick={() => save.mutate('')}>
              清除
            </Button>
          ) : null}
          <Button
            variant="primary"
            disabled={!key.trim() || save.isPending}
            onClick={() => save.mutate(key.trim())}
          >
            {save.isPending ? '保存中…' : '保存'}
          </Button>
        </>
      }
    >
      <SettingRow label="MDBList API Key">
        <input
          type="password"
          autoComplete="off"
          value={key}
          onChange={(e) => {
            setNotice(null)
            setKey(e.target.value)
          }}
          placeholder={configured ? '已保存，留空不变' : 'mdblist.com → Preferences → API'}
          className="mrd-input mrd-input-sm font-mono"
        />
      </SettingRow>
    </SettingsCard>
  )
}

const VIEWER_PLACES = { local: '局域网', remote: '外网', unknown: '来源不明，按外网处理' }

function transcodeWork(job: TranscodeSettingsResponse['running'][number]) {
  if (job.encode === 'cpu') return '全部由 CPU 处理'
  const onCpu = [job.decode === 'cpu' ? '解码' : null, job.tone === 'cpu' ? 'HDR 转换' : null].filter(Boolean)
  return onCpu.length > 0 ? `显卡编码，CPU 负责${onCpu.join('和')}` : '全部由显卡处理'
}

function TranscodeCard() {
  const queryClient = useQueryClient()
  const query = useQuery({ queryKey: ['settings', 'transcoding'], queryFn: fetchTranscodeSettings, refetchInterval: 5000 })
  const outside = query.data !== undefined && query.data.viewer.place !== 'local'
  const distance = useQuery({ queryKey: ['round-trip'], queryFn: roundTrip, enabled: outside })
  const near = outside && distance.data !== undefined && isNear(distance.data)
  const [notice, setNotice] = useState<Notice | null>(null)
  const save = useMutation({
    mutationFn: updateTranscodeSettings,
    onSuccess: (data) => {
      queryClient.setQueryData(['settings', 'transcoding'], data)
      setNotice(null)
    },
    onError: (err) => setNotice({ kind: 'error', text: errorText(err) }),
  })
  const saved = query.data
  if (!saved) return null

  const { detected } = saved
  const shown = save.isPending && save.variables ? save.variables : saved
  const change = (patch: Partial<TranscodeSettings>) =>
    save.mutate({
      enabled: shown.enabled,
      hardware: shown.hardware,
      max_jobs: shown.max_jobs,
      confirm_remote: shown.confirm_remote,
      cache_gb: shown.cache_gb,
      cache_days: shown.cache_days,
      ...patch,
    })
  const cacheSizes = [...new Set([0, 20, 50, 100, 200, shown.cache_gb])].sort((a, b) => a - b)
  const cacheDays = [...new Set([1, 3, 7, shown.cache_days])].sort((a, b) => a - b)

  return (
    <SettingsCard
      title="网页播放转码"
      badges={
        shown.enabled ? (
          <StatusDot
            ok={detected.available}
            label={detected.device ? '硬件' : detected.available ? 'CPU' : '不可用'}
          />
        ) : null
      }
      notice={notice}
    >
      <SwitchRow label="启用转码" checked={shown.enabled} onChange={(enabled) => change({ enabled })} />
      {shown.enabled ? (
        <>
          <SwitchRow label="硬件加速" checked={shown.hardware} onChange={(hardware) => change({ hardware })} />
          {shown.hardware ? (
            <SettingRow label="显卡">
              <p className="break-words text-xs" style={{ color: 'var(--mrd-text-secondary)' }}>
                {save.isPending ? '检测中…' : detected.device ? (detected.driver ?? detected.device) : detected.reason}
              </p>
            </SettingRow>
          ) : null}
          <SettingRow label="同时转码">
            <Segmented
              label="同时转码"
              size="sm"
              value={String(shown.max_jobs)}
              options={[1, 2, 3, 4].map((n) => ({ value: String(n), label: `${n} 部` }))}
              onChange={(value) => change({ max_jobs: Number(value) })}
            />
          </SettingRow>
          <SwitchRow
            label="外网转码前先确认"
            checked={shown.confirm_remote}
            onChange={(confirm_remote) => change({ confirm_remote })}
          />
          <SettingRow label="缓存上限">
            <div className="flex flex-wrap items-center gap-x-3 gap-y-1.5">
              <Segmented
                label="缓存上限"
                size="sm"
                value={String(shown.cache_gb)}
                options={cacheSizes.map((gb) => ({ value: String(gb), label: gb === 0 ? '不保留' : `${gb} GB` }))}
                onChange={(value) => change({ cache_gb: Number(value) })}
              />
              {saved.cache_bytes > 0 ? (
                <span className="text-xs" style={{ color: 'var(--mrd-text-secondary)' }}>
                  已用 {formatBytes(saved.cache_bytes)}
                </span>
              ) : null}
            </div>
          </SettingRow>
          {shown.cache_gb > 0 ? (
            <SettingRow label="保留时间">
              <Segmented
                label="保留时间"
                size="sm"
                value={String(shown.cache_days)}
                options={cacheDays.map((days) => ({ value: String(days), label: `${days} 天` }))}
                onChange={(value) => change({ cache_days: Number(value) })}
              />
            </SettingRow>
          ) : null}
          <SettingRow label="当前连接">
            <p className="break-words text-xs" style={{ color: 'var(--mrd-text-secondary)' }}>
              {[
                near ? '局域网' : VIEWER_PLACES[saved.viewer.place],
                saved.viewer.address,
                Number.isFinite(distance.data) ? `延迟 ${distance.data?.toFixed(1)} ms` : null,
              ]
                .filter(Boolean)
                .join(' · ')}
            </p>
          </SettingRow>
          {saved.running.length > 0 ? (
            <SettingRow label="正在转码">
              {saved.running.map((job, index) => (
                <p key={index} className="break-words text-xs" style={{ color: 'var(--mrd-text-secondary)' }}>
                  {job.title} · {job.width}×{job.height} · {transcodeWork(job)}
                </p>
              ))}
            </SettingRow>
          ) : null}
        </>
      ) : null}
    </SettingsCard>
  )
}

function SettingsCard({
  title,
  badges,
  notice,
  footer,
  children,
}: {
  title: string
  badges?: ReactNode
  notice?: Notice | null
  footer?: ReactNode
  children: ReactNode
}) {
  return (
    <section className="mrd-surface overflow-hidden rounded-[20px]">
      <header className="flex items-center justify-between gap-3 px-5 pb-2 pt-4">
        <h2 className="text-sm font-semibold">{title}</h2>
        {badges ? (
          <div className="flex items-center gap-3 text-[11px]" style={{ color: 'var(--mrd-text-tertiary)' }}>
            {badges}
          </div>
        ) : null}
      </header>
      <div className="divide-y divide-[var(--mrd-border-subtle)]">{children}</div>
      {footer || notice ? (
        <footer
          className="flex flex-wrap items-center justify-end gap-2 border-t px-5 py-3"
          style={{ borderColor: 'var(--mrd-border-subtle)' }}
        >
          {notice ? (
            <p
              className="mr-auto min-w-0 text-xs"
              style={{ color: notice.kind === 'success' ? 'var(--mrd-success)' : 'var(--mrd-danger)' }}
            >
              {notice.text}
            </p>
          ) : null}
          {footer}
        </footer>
      ) : null}
    </section>
  )
}

function SettingRow({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div className="grid items-center gap-x-6 gap-y-1.5 px-5 py-2.5 sm:grid-cols-[7.5rem_minmax(0,1fr)]">
      <span className="text-[13px] font-medium">{label}</span>
      <div className="min-w-0">{children}</div>
    </div>
  )
}

function SwitchRow({
  label,
  checked,
  onChange,
  nested = false,
  disabled = false,
}: {
  label: string
  checked: boolean
  onChange: (next: boolean) => void
  nested?: boolean
  disabled?: boolean
}) {
  return (
    <div className={`flex items-center justify-between gap-4 py-2.5 pr-5 ${nested ? 'pl-9' : 'pl-5'}`}>
      <span
        className={`text-[13px] ${nested ? '' : 'font-medium'}`}
        style={{ color: nested ? 'var(--mrd-text-secondary)' : undefined, opacity: disabled ? 0.5 : 1 }}
      >
        {label}
      </span>
      <Switch checked={checked} onChange={onChange} disabled={disabled} label={label} />
    </div>
  )
}

function PathInput({
  value,
  onChange,
  onPick,
}: {
  value: string
  onChange: (value: string) => void
  onPick: () => void
}) {
  return (
    <div className="flex gap-1.5">
      <input
        type="text"
        value={value}
        onChange={(e) => onChange(e.target.value)}
        className="mrd-input mrd-input-sm min-w-0 flex-1 font-mono"
      />
      <Button size="icon" aria-label="选择目录" onClick={onPick}>
        <FolderIcon size={14} />
      </Button>
    </div>
  )
}

function StatusDot({ ok, label }: { ok: boolean; label: string }) {
  return (
    <span className="inline-flex items-center gap-1.5">
      <span
        className="h-1.5 w-1.5 rounded-full"
        style={{ backgroundColor: ok ? 'var(--mrd-success)' : 'var(--mrd-border-strong)' }}
      />
      {label}
    </span>
  )
}
