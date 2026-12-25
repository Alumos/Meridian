import { useEffect, useState, type ReactNode } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { useNavigate } from '@tanstack/react-router'
import { AnimatePresence, motion } from 'motion/react'
import { Button } from '../components/Button'
import { DeliveryModeCards } from '../components/DeliveryModeCards'
import { PresetOptionGrid } from '../components/PresetOptionGrid'
import {
  ArrowLeftIcon,
  ArrowRightIcon,
  CheckIcon,
  CloudIcon,
  EyeIcon,
  EyeOffIcon,
  FolderIcon,
  KeyIcon,
  ShieldCheckIcon,
  SlidersIcon,
  SparklesIcon,
} from '../components/Icons'
import {
  P115BindPanel,
  createInitialP115BindState,
  toP115AccountPayload,
  validateP115BindState,
  type P115BindState,
} from '../components/P115BindPanel'
import { ThemeMenu } from '../components/ThemeMenu'
import { errorText } from '../lib/format'
import {
  fetchWizardStatus,
  previewClassifyLibraries,
  submitWizardBootstrap,
  type DeliveryMode,
  type LibraryDeliveryMode,
  type MediaSource,
  type OfficialPreset,
  type PresetDomain,
  type RecommendedScenarioBundle,
} from '../lib/api'
import { BrandMark } from '../components/BrandMark'

const STEPS = [
  { id: 1, title: '使用场景', subtitle: '交付方式与片源' },
  { id: 2, title: '管理员', subtitle: 'Argon2id 密码' },
  { id: 3, title: '115 与密钥', subtitle: '加密仓库托管' },
  { id: 4, title: '预设与目录', subtitle: '一键风格设定' },
  { id: 5, title: '确认启动', subtitle: '核对并初始化' },
] as const

const DELIVERY_CARDS: {
  id: DeliveryMode
  title: string
  badge: string
  description: string
}[] = [
  {
    id: 'builtin_cinema_emby',
    title: '内置 Web 影院 + Emby 直连',
    badge: '最省心推荐',
    description: '单端口即可在浏览器播片，同时直接给 Infuse / VidHub / Apple TV 挂载。',
  },
  {
    id: 'external_media_server',
    title: '外部媒体服务器协同',
    badge: '配合已有库',
    description: '专注自动整理、刮削与 4K 洗版，触发你现有的 Emby / Plex / 飞牛刷新。',
  },
  {
    id: 'hybrid_dual',
    title: '混合双模（全部启用）',
    badge: '全能力模式',
    description: '兼顾内置影院与外部媒体服务器双向进度同步，适合多设备重度玩家。',
  },
]

const SOURCE_CARDS: {
  id: MediaSource
  title: string
  description: string
}[] = [
  {
    id: 'p115_primary',
    title: '115 网盘为主',
    description: '生活事件秒级感知 + STRM / 302 直链秒开，不占本地大空间。',
  },
  {
    id: 'local_nas',
    title: '本地 / NAS 目录',
    description: '同盘硬链接零额外拷贝整理，搭配本地文件实时监控。',
  },
  {
    id: 'existing_strm',
    title: '已有 STRM 媒体库',
    description: '零破坏直接接管现有 STRM 结构，补充中文刮削与 302 代理。',
  },
  {
    id: 'p115_local_hybrid',
    title: '115 + 本地混合',
    description: '热门电影放本地硬链接，大型剧集收藏放 115 云端直出。',
  },
]

const DOMAIN_META: { domain: PresetDomain; title: string }[] = [
  { domain: 'naming', title: '命名模板' },
  { domain: 'classify', title: '分类目录（选定规则会自动生成对应媒体库）' },
  { domain: 'washing', title: '洗版优先级' },
  { domain: 'p115_guard', title: '115 风控护号' },
]

const stepVariants = {
  enter: (dir: number) => ({
    opacity: 0,
    x: dir >= 0 ? 32 : -32,
    scale: 0.985,
  }),
  center: {
    opacity: 1,
    x: 0,
    scale: 1,
  },
  exit: (dir: number) => ({
    opacity: 0,
    x: dir >= 0 ? -32 : 32,
    scale: 0.985,
  }),
}

function passwordScore(pwd: string): { score: number; label: string; color: string } {
  if (!pwd) return { score: 0, label: '等待输入', color: 'var(--mrd-border-strong)' }
  let s = 0
  if (pwd.length >= 8) s += 1
  if (pwd.length >= 12) s += 1
  if (/[a-z]/.test(pwd) && /[A-Z]/.test(pwd)) s += 1
  if (/\d/.test(pwd) && /[^A-Za-z0-9]/.test(pwd)) s += 1
  if (s <= 1) return { score: 1, label: '较弱', color: 'var(--mrd-danger)' }
  if (s === 2) return { score: 2, label: '一般', color: 'var(--mrd-warning)' }
  if (s === 3) return { score: 3, label: '良好', color: 'var(--mrd-accent)' }
  return { score: 4, label: '极强', color: 'var(--mrd-success)' }
}

function isUsernameValid(name: string): boolean {
  const trimmed = name.trim()
  return trimmed.length >= 3 && trimmed.length <= 32 && /^[A-Za-z0-9][A-Za-z0-9_.-]*$/.test(trimmed)
}

export function SetupWizardPage() {
  const navigate = useNavigate()
  const queryClient = useQueryClient()

  const statusQuery = useQuery({
    queryKey: ['wizard', 'status'],
    queryFn: fetchWizardStatus,
  })

  const [step, setStep] = useState(1)
  const [direction, setDirection] = useState(1)
  const [completedOk, setCompletedOk] = useState(false)

  // Step 1: Scenario
  const [deliveryMode, setDeliveryMode] = useState<DeliveryMode>('builtin_cinema_emby')
  const [mediaSource, setMediaSource] = useState<MediaSource>('p115_primary')

  // Step 2: Admin Account
  const [username, setUsername] = useState('admin')
  const [password, setPassword] = useState('')
  const [confirmPassword, setConfirmPassword] = useState('')

  // Step 3: 115 & Secrets
  const [p115Bind, setP115Bind] = useState<P115BindState>(() => createInitialP115BindState(true))
  const [tmdbApiKey, setTmdbApiKey] = useState('')
  const [showTmdbDrawer, setShowTmdbDrawer] = useState(false)

  // Step 4: Presets & Directories
  const [selectedPresets, setSelectedPresets] = useState<Record<PresetDomain, string>>({
    naming: 'naming.emby_standard',
    classify: 'classify.simple_two_way',
    washing: 'washing.balanced_1080p_4k',
    p115_guard: 'p115_guard.conservative',
  })
  const [libraryDelivery, setLibraryDelivery] = useState<LibraryDeliveryMode>('strm')
  const [mediaRootPath, setMediaRootPath] = useState('/media')
  const [pendingCid, setPendingCid] = useState('')
  const [targetRootCid, setTargetRootCid] = useState('')
  const [presetsTouched, setPresetsTouched] = useState(false)

  const [submitError, setSubmitError] = useState<string | null>(null)

  const wizardData = statusQuery.data
  const activeScenario: RecommendedScenarioBundle | undefined = wizardData?.scenario_matrix.find(
    (item) => item.delivery_mode === deliveryMode && item.media_source === mediaSource,
  )

  useEffect(() => {
    if (!activeScenario || presetsTouched) return
    setSelectedPresets({
      naming: activeScenario.naming_preset_id,
      classify: activeScenario.classify_preset_id,
      washing: activeScenario.washing_preset_id,
      p115_guard: activeScenario.p115_guard_preset_id,
    })
    setLibraryDelivery(activeScenario.default_library_delivery)
  }, [activeScenario, presetsTouched])

  const bootstrapMutation = useMutation({
    mutationFn: submitWizardBootstrap,
    onSuccess: async (res) => {
      setSubmitError(null)
      setCompletedOk(true)
      queryClient.setQueryData(['auth', 'me'], res.admin_user)
      await queryClient.invalidateQueries({ queryKey: ['system', 'health'] })
      await queryClient.invalidateQueries({ queryKey: ['wizard', 'status'] })
      window.setTimeout(() => {
        void navigate({ to: '/' })
      }, 950)
    },
    onError: (err) => {
      setSubmitError(errorText(err, '初始化提交失败，请检查服务连接'))
    },
  })

  function goToStep(next: number) {
    setDirection(next >= step ? 1 : -1)
    setSubmitError(null)
    setStep(next)
  }

  function stepValidationError(currentStep: number): string | null {
    if (currentStep === 2) {
      if (!isUsernameValid(username)) {
        return '用户名需 3-32 位，以字母或数字开头，仅支持字母、数字及 _ - .'
      }
      if (password.length < 8 || !password.trim()) {
        return '管理员密码至少需要 8 个字符且不能全为空白'
      }
      if (password !== confirmPassword) {
        return '两次输入的密码不一致'
      }
    }
    if (currentStep === 3) {
      return validateP115BindState(p115Bind)
    }
    if (currentStep === 4) {
      if (!mediaRootPath.trim()) {
        return '请填写媒体库默认根路径（例如 /media）'
      }
    }
    return null
  }

  function handleNext() {
    const err = stepValidationError(step)
    if (err) {
      setSubmitError(err)
      return
    }
    if (step < 5) {
      goToStep(step + 1)
    }
  }

  function handleBootstrapSubmit() {
    setSubmitError(null)
    bootstrapMutation.mutate({
      admin_username: username.trim(),
      admin_password: password,
      delivery_mode: deliveryMode,
      media_source: mediaSource,
      presets: DOMAIN_META.map(({ domain }) => ({
        domain,
        preset_id: selectedPresets[domain],
        override_patch: {},
      })),
      p115: toP115AccountPayload(p115Bind),
      tmdb_api_key: tmdbApiKey.trim() || undefined,
      library_delivery_mode: libraryDelivery,
      media_root_path: mediaRootPath.trim() || '/media',
      pending_cid: pendingCid.trim() || undefined,
      target_root_cid: targetRootCid.trim() || undefined,
    })
  }

  const catalogByDomain = (domain: PresetDomain): OfficialPreset[] =>
    (wizardData?.preset_catalog ?? []).filter((p) => p.domain === domain)

  const selectedClassifyPreset = (wizardData?.preset_catalog ?? []).find(
    (p) => p.id === selectedPresets.classify,
  )
  const previewLibraries = selectedClassifyPreset
    ? previewClassifyLibraries(selectedClassifyPreset.config, mediaRootPath)
    : []

  return (
    <div className="relative flex min-h-screen flex-col px-4 pb-6 pt-4 sm:px-8">
      <div className="mrd-ambient-bg" />

      {/* Top Glass Header & 5-Step Progress Indicator */}
      <header className="mrd-glass sticky top-3 z-30 mx-auto w-full max-w-5xl rounded-2xl px-4 py-3 sm:px-6">
        <div className="flex flex-wrap items-center justify-between gap-3">
          <div className="flex items-center gap-2.5">
            <BrandMark />
            <div>
              <h1 className="text-sm font-semibold tracking-tight">Meridian 首次部署向导</h1>
              <p className="text-[11px]" style={{ color: 'var(--mrd-text-tertiary)' }}>
                5 步完成安全底座、115 托管与一键预设（约 3 分钟）
              </p>
            </div>
          </div>
          <ThemeMenu />
        </div>

        <nav aria-label="向导进度" className="mt-3.5 grid grid-cols-5 gap-2">
          {STEPS.map((item) => {
            const done = item.id < step || completedOk
            const active = item.id === step && !completedOk
            const clickable = item.id < step && !completedOk
            return (
              <button
                key={item.id}
                type="button"
                disabled={!clickable}
                onClick={() => clickable && goToStep(item.id)}
                className="group flex cursor-pointer flex-col gap-1.5 text-left disabled:cursor-default"
              >
                <div
                  className="relative h-1.5 w-full overflow-hidden rounded-full"
                  style={{ backgroundColor: 'var(--mrd-bg-subtle)' }}
                >
                  <motion.div
                    initial={false}
                    animate={{ width: done || active ? '100%' : '0%' }}
                    transition={{ type: 'spring', stiffness: 300, damping: 28 }}
                    className="h-full rounded-full"
                    style={{
                      backgroundColor: done ? 'var(--mrd-success)' : 'var(--mrd-accent)',
                    }}
                  />
                </div>
                <div className="flex items-center gap-1.5">
                  <span
                    className="flex h-4 w-4 shrink-0 items-center justify-center rounded-full text-[10px] font-semibold"
                    style={{
                      backgroundColor: done
                        ? 'var(--mrd-success)'
                        : active
                          ? 'var(--mrd-accent)'
                          : 'var(--mrd-bg-subtle)',
                      color: done || active ? '#ffffff' : 'var(--mrd-text-tertiary)',
                    }}
                  >
                    {done ? <CheckIcon size={10} /> : item.id}
                  </span>
                  <span
                    className="truncate text-xs font-medium"
                    style={{
                      color: active || done ? 'var(--mrd-text-primary)' : 'var(--mrd-text-tertiary)',
                    }}
                  >
                    {item.title}
                  </span>
                </div>
              </button>
            )
          })}
        </nav>
      </header>

      {/* Main Step Viewport */}
      <main className="mx-auto mt-5 w-full max-w-4xl flex-1">
        <AnimatePresence mode="wait" custom={direction}>
          {completedOk ? (
            <motion.section
              key="done"
              initial={{ opacity: 0, scale: 0.94 }}
              animate={{ opacity: 1, scale: 1 }}
              transition={{ type: 'spring', stiffness: 280, damping: 24 }}
              className="mrd-glass mx-auto max-w-lg rounded-[26px] p-10 text-center"
            >
              <motion.div
                initial={{ scale: 0.5, rotate: -15 }}
                animate={{ scale: 1, rotate: 0 }}
                transition={{ type: 'spring', stiffness: 340, damping: 18, delay: 0.08 }}
                className="mx-auto flex h-16 w-16 items-center justify-center rounded-full text-white"
                style={{ backgroundColor: 'var(--mrd-success)' }}
              >
                <CheckIcon size={32} />
              </motion.div>
              <h2 className="mt-5 text-2xl font-semibold tracking-tight">Meridian 初始化完成</h2>
              <p className="mt-2 text-sm" style={{ color: 'var(--mrd-text-secondary)' }}>
                管理员凭据与密钥已加密落库，正在为你进入工作台…
              </p>
            </motion.section>
          ) : (
            <motion.section
              key={step}
              custom={direction}
              variants={stepVariants}
              initial="enter"
              animate="center"
              exit="exit"
              transition={{ type: 'spring', stiffness: 320, damping: 30 }}
              className="mrd-surface rounded-[26px] p-5 sm:p-7"
            >
              {step === 1 && (
                <Step1Scenario
                  deliveryMode={deliveryMode}
                  setDeliveryMode={(v) => {
                    setDeliveryMode(v)
                    setPresetsTouched(false)
                  }}
                  mediaSource={mediaSource}
                  setMediaSource={(v) => {
                    setMediaSource(v)
                    setPresetsTouched(false)
                  }}
                  activeScenario={activeScenario}
                  catalog={wizardData?.preset_catalog ?? []}
                />
              )}

              {step === 2 && (
                <Step2AdminAccount
                  username={username}
                  setUsername={setUsername}
                  password={password}
                  setPassword={setPassword}
                  confirmPassword={confirmPassword}
                  setConfirmPassword={setConfirmPassword}
                />
              )}

              {step === 3 && (
                <div>
                  <StepHeader
                    eyebrow="STEP 3 · 凭据加密仓库"
                    title="连接 115 网盘与第三方密钥"
                    description="支持全部 18 端扫码、官方 OpenAPI 扫码授权或手填 Cookie/Token，所有凭据经 AES-256-GCM 密文封存。"
                    icon={<CloudIcon size={20} />}
                  />

                  <P115BindPanel
                    mode="wizard"
                    allowSkip
                    clientOptions={wizardData?.p115_client_options ?? []}
                    value={p115Bind}
                    onChange={setP115Bind}
                  />

                  <div className="mt-5 rounded-2xl border p-4" style={{ borderColor: 'var(--mrd-border-subtle)' }}>
                    <button
                      type="button"
                      onClick={() => setShowTmdbDrawer(!showTmdbDrawer)}
                      className="flex w-full cursor-pointer items-center justify-between text-xs font-medium"
                    >
                      <span className="flex items-center gap-2">
                        <KeyIcon size={15} style={{ color: 'var(--mrd-accent)' }} />
                        <span>选填：配置 TMDb API Key（刮削海报与剧情简介，AES-256-GCM 加密存放）</span>
                      </span>
                      <span style={{ color: 'var(--mrd-accent)' }}>{showTmdbDrawer ? '收起' : '展开填写'}</span>
                    </button>
                    <AnimatePresence initial={false}>
                      {showTmdbDrawer && (
                        <motion.div
                          initial={{ opacity: 0, height: 0 }}
                          animate={{ opacity: 1, height: 'auto' }}
                          exit={{ opacity: 0, height: 0 }}
                          className="overflow-hidden"
                        >
                          <input
                            type="password"
                            value={tmdbApiKey}
                            onChange={(e) => setTmdbApiKey(e.target.value)}
                            placeholder="粘贴你的 TMDb API v3 Key 或 Read Access Token（可留空）"
                            className="mrd-input mt-3 text-xs"
                          />
                        </motion.div>
                      )}
                    </AnimatePresence>
                  </div>
                </div>
              )}

              {step === 4 && (
                <Step4PresetsAndPaths
                  selectedPresets={selectedPresets}
                  onSelectPreset={(domain, id) => {
                    setPresetsTouched(true)
                    setSelectedPresets((prev) => ({ ...prev, [domain]: id }))
                  }}
                  catalogByDomain={catalogByDomain}
                  previewLibraries={previewLibraries}
                  libraryDelivery={libraryDelivery}
                  setLibraryDelivery={setLibraryDelivery}
                  mediaRootPath={mediaRootPath}
                  setMediaRootPath={setMediaRootPath}
                  pendingCid={pendingCid}
                  setPendingCid={setPendingCid}
                  targetRootCid={targetRootCid}
                  setTargetRootCid={setTargetRootCid}
                  showCloudCids={mediaSource !== 'local_nas'}
                />
              )}

              {step === 5 && (
                <Step5Review
                  deliveryMode={deliveryMode}
                  mediaSource={mediaSource}
                  username={username}
                  p115Bind={p115Bind}
                  tmdbApiKey={tmdbApiKey}
                  selectedPresets={selectedPresets}
                  catalog={wizardData?.preset_catalog ?? []}
                  previewLibraries={previewLibraries}
                  libraryDelivery={libraryDelivery}
                  mediaRootPath={mediaRootPath}
                  onJumpTo={goToStep}
                />
              )}

              <AnimatePresence initial={false}>
                {submitError && (
                  <motion.div
                    initial={{ opacity: 0, height: 0 }}
                    animate={{ opacity: 1, height: 'auto' }}
                    exit={{ opacity: 0, height: 0 }}
                    className="mt-5 overflow-hidden"
                  >
                    <div
                      role="alert"
                      className="rounded-2xl px-4 py-3 text-xs font-medium"
                      style={{ backgroundColor: 'var(--mrd-danger-soft)', color: 'var(--mrd-danger)' }}
                    >
                      {submitError}
                    </div>
                  </motion.div>
                )}
              </AnimatePresence>
            </motion.section>
          )}
        </AnimatePresence>
      </main>

      {/* Sticky Bottom Liquid Glass Action Bar */}
      {!completedOk && (
        <footer className="sticky bottom-3 z-30 mx-auto mt-4 w-full max-w-4xl">
          <div className="mrd-glass flex w-full items-center justify-between gap-3 rounded-2xl px-4 py-2.5 sm:px-6">
            <Button onClick={() => step > 1 && goToStep(step - 1)} disabled={step === 1 || bootstrapMutation.isPending}>
              <ArrowLeftIcon size={15} />
              <span>上一步</span>
            </Button>

            <span className="hidden text-xs sm:inline" style={{ color: 'var(--mrd-text-tertiary)' }}>
              第 {step} / 5 步 · {STEPS[step - 1].subtitle}
            </span>

            {step < 5 ? (
              <motion.button
                type="button"
                whileTap={{ scale: 0.97 }}
                onClick={handleNext}
                className="inline-flex cursor-pointer items-center gap-1.5 rounded-xl px-5 py-2.5 text-xs font-semibold text-white"
                style={{ backgroundColor: 'var(--mrd-accent)' }}
              >
                <span>下一步</span>
                <ArrowRightIcon size={15} />
              </motion.button>
            ) : (
              <motion.button
                type="button"
                whileTap={{ scale: 0.97 }}
                onClick={handleBootstrapSubmit}
                disabled={bootstrapMutation.isPending}
                className="inline-flex cursor-pointer items-center gap-1.5 rounded-xl px-5 py-2.5 text-xs font-semibold text-white disabled:opacity-60"
                style={{ backgroundColor: 'var(--mrd-success)' }}
              >
                <CheckIcon size={15} />
                <span>{bootstrapMutation.isPending ? '正在加密初始化…' : '完成初始化并进入工作台'}</span>
              </motion.button>
            )}
          </div>
        </footer>
      )}
    </div>
  )
}

function StepHeader({
  eyebrow,
  title,
  description,
  icon,
}: {
  eyebrow: string
  title: string
  description: string
  icon: ReactNode
}) {
  return (
    <div className="mb-4 flex items-start gap-3">
      <div
        className="flex h-10 w-10 shrink-0 items-center justify-center rounded-2xl"
        style={{ backgroundColor: 'var(--mrd-accent-soft)', color: 'var(--mrd-accent)' }}
      >
        {icon}
      </div>
      <div>
        <p className="text-[11px] font-semibold tracking-wide" style={{ color: 'var(--mrd-accent)' }}>
          {eyebrow}
        </p>
        <h2 className="mt-0.5 text-lg font-semibold tracking-tight sm:text-xl">{title}</h2>
        <p className="mt-0.5 text-xs sm:text-sm" style={{ color: 'var(--mrd-text-secondary)' }}>
          {description}
        </p>
      </div>
    </div>
  )
}

function Step1Scenario({
  deliveryMode,
  setDeliveryMode,
  mediaSource,
  setMediaSource,
  activeScenario,
  catalog,
}: {
  deliveryMode: DeliveryMode
  setDeliveryMode: (v: DeliveryMode) => void
  mediaSource: MediaSource
  setMediaSource: (v: MediaSource) => void
  activeScenario?: RecommendedScenarioBundle
  catalog: OfficialPreset[]
}) {
  const presetTitle = (id?: string) => catalog.find((p) => p.id === id)?.title ?? id ?? ''

  return (
    <div>
      <StepHeader
        eyebrow="STEP 1 · 场景向导"
        title="你打算怎样使用 Meridian？"
        description="选择你的播放方式与片源所在位置，系统会自动帮你配好最合适的一整套预设。"
        icon={<SparklesIcon size={20} />}
      />

      <div className="space-y-4">
        <div>
          <h3 className="mb-2 text-xs font-semibold uppercase tracking-wider" style={{ color: 'var(--mrd-text-tertiary)' }}>
            1. 观影交付方式
          </h3>
          <div className="grid gap-2.5 md:grid-cols-3">
            {DELIVERY_CARDS.map((card) => {
              const active = deliveryMode === card.id
              return (
                <motion.button
                  key={card.id}
                  type="button"
                  whileTap={{ scale: 0.985 }}
                  onClick={() => setDeliveryMode(card.id)}
                  className="cursor-pointer rounded-2xl border p-3.5 text-left transition-all"
                  style={{
                    backgroundColor: active ? 'var(--mrd-accent-soft)' : 'var(--mrd-bg-subtle)',
                    borderColor: active ? 'var(--mrd-accent)' : 'var(--mrd-border-subtle)',
                  }}
                >
                  <div className="flex items-center justify-between gap-2">
                    <span className="text-sm font-semibold">{card.title}</span>
                  </div>
                  <span
                    className="mt-1 inline-block rounded-full px-2 py-0.5 text-[10px] font-medium"
                    style={{
                      backgroundColor: active ? 'var(--mrd-accent)' : 'var(--mrd-bg-elevated)',
                      color: active ? '#ffffff' : 'var(--mrd-text-secondary)',
                    }}
                  >
                    {card.badge}
                  </span>
                  <p className="mt-2 text-xs leading-relaxed" style={{ color: 'var(--mrd-text-secondary)' }}>
                    {card.description}
                  </p>
                </motion.button>
              )
            })}
          </div>
        </div>

        <div>
          <h3 className="mb-2 text-xs font-semibold uppercase tracking-wider" style={{ color: 'var(--mrd-text-tertiary)' }}>
            2. 主要片源位置
          </h3>
          <div className="grid gap-2.5 sm:grid-cols-2">
            {SOURCE_CARDS.map((card) => {
              const active = mediaSource === card.id
              return (
                <motion.button
                  key={card.id}
                  type="button"
                  whileTap={{ scale: 0.985 }}
                  onClick={() => setMediaSource(card.id)}
                  className="cursor-pointer rounded-2xl border p-3.5 text-left transition-all"
                  style={{
                    backgroundColor: active ? 'var(--mrd-accent-soft)' : 'var(--mrd-bg-subtle)',
                    borderColor: active ? 'var(--mrd-accent)' : 'var(--mrd-border-subtle)',
                  }}
                >
                  <div className="flex items-center justify-between">
                    <span className="text-sm font-semibold">{card.title}</span>
                    {active && <CheckIcon size={16} style={{ color: 'var(--mrd-accent)' }} />}
                  </div>
                  <p className="mt-1 text-xs leading-relaxed" style={{ color: 'var(--mrd-text-secondary)' }}>
                    {card.description}
                  </p>
                </motion.button>
              )
            })}
          </div>
        </div>

        {activeScenario && (
          <motion.div
            layout
            className="rounded-2xl border p-3.5"
            style={{
              backgroundColor: 'var(--mrd-bg-subtle)',
              borderColor: 'var(--mrd-border-subtle)',
            }}
          >
            <p className="text-xs font-semibold" style={{ color: 'var(--mrd-accent)' }}>
              已为你匹配最佳默认方案：{activeScenario.summary}
            </p>
            <div className="mt-2.5 flex flex-wrap gap-2 text-[11px]">
              <span className="rounded-full px-2.5 py-1" style={{ backgroundColor: 'var(--mrd-bg-elevated)' }}>
                命名：{presetTitle(activeScenario.naming_preset_id)}
              </span>
              <span className="rounded-full px-2.5 py-1" style={{ backgroundColor: 'var(--mrd-bg-elevated)' }}>
                分类：{presetTitle(activeScenario.classify_preset_id)}
              </span>
              <span className="rounded-full px-2.5 py-1" style={{ backgroundColor: 'var(--mrd-bg-elevated)' }}>
                洗版：{presetTitle(activeScenario.washing_preset_id)}
              </span>
              <span className="rounded-full px-2.5 py-1" style={{ backgroundColor: 'var(--mrd-bg-elevated)' }}>
                护号：{presetTitle(activeScenario.p115_guard_preset_id)}
              </span>
            </div>
          </motion.div>
        )}
      </div>
    </div>
  )
}

function Step2AdminAccount({
  username,
  setUsername,
  password,
  setPassword,
  confirmPassword,
  setConfirmPassword,
}: {
  username: string
  setUsername: (v: string) => void
  password: string
  setPassword: (v: string) => void
  confirmPassword: string
  setConfirmPassword: (v: string) => void
}) {
  const [showPwd, setShowPwd] = useState(false)
  const strength = passwordScore(password)

  return (
    <div>
      <StepHeader
        eyebrow="STEP 2 · 安全账户"
        title="创建超级管理员账号"
        description="密码将使用高强度 Argon2id（独立随机盐）单向加密保存，数据库内绝不存明文。"
        icon={<ShieldCheckIcon size={20} />}
      />

      <div className="mx-auto max-w-md space-y-4">
        <div>
          <label className="mb-1.5 block text-xs font-medium" style={{ color: 'var(--mrd-text-secondary)' }}>
            管理员用户名
          </label>
          <input
            type="text"
            value={username}
            onChange={(e) => setUsername(e.target.value)}
            placeholder="例如 admin 或 alumos"
            className="mrd-input"
          />
          <p className="mt-1 text-[11px]" style={{ color: 'var(--mrd-text-tertiary)' }}>
            3 - 32 位，字母或数字开头，支持字母、数字、下划线、短横线或点号
          </p>
        </div>

        <div>
          <label className="mb-1.5 block text-xs font-medium" style={{ color: 'var(--mrd-text-secondary)' }}>
            登录密码
          </label>
          <div className="relative">
            <input
              type={showPwd ? 'text' : 'password'}
              value={password}
              onChange={(e) => setPassword(e.target.value)}
              placeholder="至少 8 位密码"
              className="mrd-input pr-11"
            />
            <button
              type="button"
              onClick={() => setShowPwd(!showPwd)}
              aria-label={showPwd ? '隐藏密码' : '显示密码'}
              className="absolute inset-y-0 right-2 flex cursor-pointer items-center px-2"
              style={{ color: 'var(--mrd-text-tertiary)' }}
            >
              {showPwd ? <EyeOffIcon size={17} /> : <EyeIcon size={17} />}
            </button>
          </div>

          <div className="mt-2.5 flex items-center gap-2">
            <div className="grid flex-1 grid-cols-4 gap-1.5">
              {[1, 2, 3, 4].map((idx) => (
                <div
                  key={idx}
                  className="h-1.5 rounded-full transition-colors duration-200"
                  style={{
                    backgroundColor:
                      strength.score >= idx ? strength.color : 'var(--mrd-bg-subtle)',
                  }}
                />
              ))}
            </div>
            <span className="text-[11px] font-medium" style={{ color: strength.color }}>
              {strength.label}
            </span>
          </div>
        </div>

        <div>
          <label className="mb-1.5 block text-xs font-medium" style={{ color: 'var(--mrd-text-secondary)' }}>
            确认密码
          </label>
          <input
            type={showPwd ? 'text' : 'password'}
            value={confirmPassword}
            onChange={(e) => setConfirmPassword(e.target.value)}
            placeholder="再次输入密码核对"
            className="mrd-input"
          />
          {confirmPassword && confirmPassword !== password && (
            <p className="mt-1 text-xs" style={{ color: 'var(--mrd-danger)' }}>
              两次输入的密码不一致
            </p>
          )}
        </div>
      </div>
    </div>
  )
}

function Step4PresetsAndPaths({
  selectedPresets,
  onSelectPreset,
  catalogByDomain,
  previewLibraries,
  libraryDelivery,
  setLibraryDelivery,
  mediaRootPath,
  setMediaRootPath,
  pendingCid,
  setPendingCid,
  targetRootCid,
  setTargetRootCid,
  showCloudCids,
}: {
  selectedPresets: Record<PresetDomain, string>
  onSelectPreset: (domain: PresetDomain, id: string) => void
  catalogByDomain: (domain: PresetDomain) => OfficialPreset[]
  previewLibraries: { name: string; rootPath: string }[]
  libraryDelivery: LibraryDeliveryMode
  setLibraryDelivery: (v: LibraryDeliveryMode) => void
  mediaRootPath: string
  setMediaRootPath: (v: string) => void
  pendingCid: string
  setPendingCid: (v: string) => void
  targetRootCid: string
  setTargetRootCid: (v: string) => void
  showCloudCids: boolean
}) {
  return (
    <div>
      <StepHeader
        eyebrow="STEP 4 · 一键预设与目录"
        title="确认四大核心预设与媒体库生成方式"
        description="选择哪套分类预设，初始化就会按对应的细分规则自动帮你建好全部媒体库；无需手写一条规则。"
        icon={<SlidersIcon size={20} />}
      />

      <div className="space-y-5">
        {DOMAIN_META.map(({ domain, title }) => {
          const opts = catalogByDomain(domain)
          return (
            <div key={domain}>
              <h3 className="mb-2 text-xs font-semibold" style={{ color: 'var(--mrd-text-secondary)' }}>
                {title}
              </h3>
              <PresetOptionGrid
                options={opts}
                selectedId={selectedPresets[domain]}
                onSelect={(opt) => onSelectPreset(domain, opt.id)}
                showHighlights
                compact
              />

              {domain === 'classify' && previewLibraries.length > 0 && (
                <div
                  className="mt-2.5 rounded-2xl border p-3.5"
                  style={{ backgroundColor: 'var(--mrd-bg-subtle)', borderColor: 'var(--mrd-border-subtle)' }}
                >
                  <p className="text-xs font-medium" style={{ color: 'var(--mrd-accent)' }}>
                    按当前分类方案，将为你自动创建以下 {previewLibraries.length} 个细分媒体库：
                  </p>
                  <div className="mt-2 flex flex-wrap gap-1.5">
                    {previewLibraries.map((lib) => (
                      <span
                        key={lib.rootPath}
                        className="rounded-lg px-2.5 py-1 text-[11px]"
                        style={{ backgroundColor: 'var(--mrd-bg-elevated)' }}
                      >
                        <strong className="font-medium">{lib.name}</strong>
                        <span className="ml-1.5 font-mono text-[10px]" style={{ color: 'var(--mrd-text-tertiary)' }}>
                          {lib.rootPath}
                        </span>
                      </span>
                    ))}
                  </div>
                </div>
              )}
            </div>
          )
        })}

        <div
          className="space-y-4 rounded-2xl border p-4 sm:p-5"
          style={{ backgroundColor: 'var(--mrd-bg-subtle)', borderColor: 'var(--mrd-border-subtle)' }}
        >
          <div className="flex items-center gap-2 text-xs font-semibold">
            <FolderIcon size={15} style={{ color: 'var(--mrd-accent)' }} />
            <span>媒体库以哪种方式保存到本地 / 供给播放器？</span>
          </div>

          <DeliveryModeCards value={libraryDelivery} onChange={setLibraryDelivery} />

          <div className="grid gap-3 sm:grid-cols-2">
            <div className={showCloudCids ? '' : 'sm:col-span-2'}>
              <label className="mb-1 block text-xs font-medium" style={{ color: 'var(--mrd-text-secondary)' }}>
                媒体库本地根目录
              </label>
              <input
                type="text"
                value={mediaRootPath}
                onChange={(e) => setMediaRootPath(e.target.value)}
                placeholder="/media"
                className="mrd-input font-mono text-xs"
              />
            </div>

            {showCloudCids && (
              <>
                <div>
                  <label className="mb-1 block text-xs font-medium" style={{ color: 'var(--mrd-text-secondary)' }}>
                    115 待整理目录 CID（选填）
                  </label>
                  <input
                    type="text"
                    value={pendingCid}
                    onChange={(e) => setPendingCid(e.target.value)}
                    placeholder="例如：281920123456（不可填 0）"
                    className="mrd-input font-mono text-xs"
                  />
                </div>
                <div className="sm:col-span-2">
                  <label className="mb-1 block text-xs font-medium" style={{ color: 'var(--mrd-text-secondary)' }}>
                    115 整理目标根目录 CID（选填）
                  </label>
                  <input
                    type="text"
                    value={targetRootCid}
                    onChange={(e) => setTargetRootCid(e.target.value)}
                    placeholder="例如：281920999888（不可填 0）"
                    className="mrd-input font-mono text-xs"
                  />
                </div>
              </>
            )}
          </div>
        </div>
      </div>
    </div>
  )
}

function Step5Review({
  deliveryMode,
  mediaSource,
  username,
  p115Bind,
  tmdbApiKey,
  selectedPresets,
  catalog,
  previewLibraries,
  libraryDelivery,
  mediaRootPath,
  onJumpTo,
}: {
  deliveryMode: DeliveryMode
  mediaSource: MediaSource
  username: string
  p115Bind: P115BindState
  tmdbApiKey: string
  selectedPresets: Record<PresetDomain, string>
  catalog: OfficialPreset[]
  previewLibraries: { name: string; rootPath: string }[]
  libraryDelivery: LibraryDeliveryMode
  mediaRootPath: string
  onJumpTo: (step: number) => void
}) {
  const deliveryName = DELIVERY_CARDS.find((c) => c.id === deliveryMode)?.title ?? deliveryMode
  const sourceName = SOURCE_CARDS.find((c) => c.id === mediaSource)?.title ?? mediaSource
  const presetName = (domain: PresetDomain) =>
    catalog.find((p) => p.id === selectedPresets[domain])?.title ?? selectedPresets[domain]

  let p115Summary = '暂不配置（可随时在左侧「网盘号池管理」补充）'
  if (p115Bind.tab === 'qr' && p115Bind.qrConfirmed) {
    p115Summary = `18 端扫码已确认：${p115Bind.qrConfirmed.userName} (${p115Bind.qrConfirmed.ssoent})`
  } else if (p115Bind.tab === 'openapi_qr' && p115Bind.openApiConfirmed) {
    p115Summary = `OpenAPI 扫码已授权：${p115Bind.openApiConfirmed.userName}`
  } else if (p115Bind.tab === 'cookie') {
    p115Summary = `手动 Cookie 凭据（${p115Bind.cookieClientApp}）`
  } else if (p115Bind.tab === 'openapi_token') {
    p115Summary = 'OpenAPI Access / Refresh Token'
  }

  return (
    <div>
      <StepHeader
        eyebrow="STEP 5 · 总览确认"
        title="核对你的初始配置并一键启动"
        description={`提交后将创建管理员、加密保存凭据、应用 4 套预设并建立 ${previewLibraries.length} 个媒体库。`}
        icon={<CheckIcon size={20} />}
      />

      <div className="grid gap-3.5 sm:grid-cols-2">
        <SummaryCard title="场景与模式" stepNo={1} onEdit={() => onJumpTo(1)}>
          <p>{deliveryName}</p>
          <p className="mt-1 text-xs" style={{ color: 'var(--mrd-text-tertiary)' }}>
            片源：{sourceName}
          </p>
        </SummaryCard>

        <SummaryCard title="超级管理员" stepNo={2} onEdit={() => onJumpTo(2)}>
          <p>{username.trim()}</p>
          <p className="mt-1 text-xs" style={{ color: 'var(--mrd-text-tertiary)' }}>
            密码保护：Argon2id（每用户独立随机盐）
          </p>
        </SummaryCard>

        <SummaryCard title="Secret Vault 加密托管" stepNo={3} onEdit={() => onJumpTo(3)}>
          <p>{p115Summary}</p>
          <p className="mt-1 text-xs" style={{ color: 'var(--mrd-text-tertiary)' }}>
            TMDb API Key：{tmdbApiKey.trim() ? '已填写（将加密入库）' : '未填写'}
          </p>
        </SummaryCard>

        <SummaryCard title="预设与媒体库" stepNo={4} onEdit={() => onJumpTo(4)}>
          <p>
            {presetName('naming')} · {presetName('classify')}
          </p>
          <p className="mt-1 text-xs" style={{ color: 'var(--mrd-text-tertiary)' }}>
            将生成 {previewLibraries.length} 个媒体库 · 交付方式 {libraryDelivery.toUpperCase()} ({mediaRootPath || '/media'})
          </p>
        </SummaryCard>
      </div>
    </div>
  )
}

function SummaryCard({
  title,
  stepNo,
  onEdit,
  children,
}: {
  title: string
  stepNo: number
  onEdit: () => void
  children: ReactNode
}) {
  return (
    <div
      className="rounded-2xl border p-4"
      style={{ backgroundColor: 'var(--mrd-bg-subtle)', borderColor: 'var(--mrd-border-subtle)' }}
    >
      <div className="flex items-center justify-between">
        <span className="text-xs font-semibold" style={{ color: 'var(--mrd-accent)' }}>
          {title}
        </span>
        <button
          type="button"
          onClick={onEdit}
          className="cursor-pointer text-[11px] font-medium hover:underline"
          style={{ color: 'var(--mrd-text-tertiary)' }}
        >
          修改第 {stepNo} 步
        </button>
      </div>
      <div className="mt-2 text-sm font-medium">{children}</div>
    </div>
  )
}
