import { useEffect, useMemo, useState } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { motion } from 'motion/react'
import { Button, LinkButton } from '../components/Button'
import { AppShell } from '../components/AppShell'
import { notify } from '../components/Toaster'
import { ArrowRightIcon, ChevronDownIcon, HistoryIcon, RefreshIcon } from '../components/Icons'
import { PresetOptionGrid } from '../components/PresetOptionGrid'
import {
  ClassifyVisualEditor,
  NamingVisualEditor,
  P115GuardVisualEditor,
  WashingVisualEditor,
  cloneConfigObj,
  computeMergePatch,
} from '../components/PresetVisualEditors'
import { errorText } from '../lib/format'
import {
  fetchPresetRevisions,
  fetchPresets,
  previewClassifyLibraries,
  recomputeWashing,
  rollbackPreset,
  updatePreset,
  type PresetDomain,
  type PresetDomainView,
  type SessionUserInfo,
} from '../lib/api'

export function PresetsPage({ user }: { user: SessionUserInfo }) {
  const presetsQuery = useQuery({
    queryKey: ['presets', 'all'],
    queryFn: fetchPresets,
  })
  const [selectedDomain, setSelectedDomain] = useState<PresetDomain>('classify')

  const presets = presetsQuery.data ?? []
  const active = presets.find((p) => p.domain === selectedDomain) ?? presets[0] ?? null

  return (
    <AppShell
      user={user}
      title="预设与规则"
    >
      <div className="space-y-5">
        <div className="grid gap-3 sm:grid-cols-2 lg:grid-cols-4">
          {presets.map((preset) => {
            const isSelected = active?.domain === preset.domain
            const opt = preset.options.find((o) => o.id === preset.active_preset_id)
            const hasOverride = Object.keys(preset.override_patch ?? {}).length > 0
            return (
              <button
                key={preset.domain}
                type="button"
                onClick={() => setSelectedDomain(preset.domain)}
                className="cursor-pointer rounded-2xl border p-4 text-left transition-all"
                style={{
                  backgroundColor: isSelected ? 'var(--mrd-accent-soft)' : 'var(--mrd-bg-surface)',
                  borderColor: isSelected ? 'var(--mrd-accent)' : 'var(--mrd-border-subtle)',
                }}
              >
                <div className="flex items-center justify-between gap-2">
                  <span className="text-xs font-semibold" style={{ color: 'var(--mrd-accent)' }}>
                    {preset.display_name}
                  </span>
                  <span
                    className="rounded-full px-2 py-0.5 text-[10px] font-medium"
                    style={{
                      backgroundColor: hasOverride ? 'var(--mrd-accent-soft)' : 'var(--mrd-bg-subtle)',
                      color: hasOverride ? 'var(--mrd-accent)' : 'var(--mrd-text-tertiary)',
                    }}
                  >
                    {hasOverride ? '已微调' : '官方方案'}
                  </span>
                </div>
                <p className="mt-1.5 text-sm font-semibold">{opt?.title ?? preset.active_preset_id}</p>
                <p className="mt-1 text-[11px]" style={{ color: 'var(--mrd-text-tertiary)' }}>
                  {hasOverride ? '在推荐方案基础上做了个性调整' : '遵循推荐默认规则运行'}
                </p>
              </button>
            )
          })}
        </div>

        {active && <PresetDomainWorkbench preset={active} />}
      </div>
    </AppShell>
  )
}

function PresetDomainWorkbench({ preset }: { preset: PresetDomainView }) {
  const queryClient = useQueryClient()
  const [selectedPresetId, setSelectedPresetId] = useState(preset.active_preset_id)
  const [draftConfig, setDraftConfig] = useState<Record<string, unknown>>(() =>
    cloneConfigObj(preset.effective_config),
  )
  const [summary, setSummary] = useState('')
  const [errorMsg, setErrorMsg] = useState<string | null>(null)
  const [historyOpen, setHistoryOpen] = useState(false)

  useEffect(() => {
    setSelectedPresetId(preset.active_preset_id)
    setDraftConfig(cloneConfigObj(preset.effective_config))
    setErrorMsg(null)
  }, [preset.domain, preset.active_preset_id, preset.effective_config])

  const revisionsQuery = useQuery({
    queryKey: ['presets', preset.domain, 'revisions'],
    queryFn: () => fetchPresetRevisions(preset.domain),
    enabled: historyOpen,
  })

  const selectedOfficial = useMemo(
    () => preset.options.find((o) => o.id === selectedPresetId) ?? preset.options[0],
    [preset.options, selectedPresetId],
  )

  const computedPatch = useMemo(() => {
    if (!selectedOfficial) return {}
    return computeMergePatch(selectedOfficial.config, draftConfig)
  }, [selectedOfficial, draftConfig])

  const isCustomizedFromBase = Object.keys(computedPatch).length > 0

  const saveMutation = useMutation({
    mutationFn: (body: {
      preset_id: string
      inheritance_mode: 'linked' | 'detached'
      override_patch: Record<string, unknown>
      change_summary?: string
    }) => updatePreset(preset.domain, body),
    onSuccess: async () => {
      setErrorMsg(null)
      setSummary('')
      notifySaved('更改已保存并立即生效。')
      await queryClient.invalidateQueries({ queryKey: ['presets'] })
      await queryClient.invalidateQueries({ queryKey: ['system', 'overview'] })
    },
    onError: (err) => {
      setErrorMsg(errorText(err, '保存更改失败，请检查输入参数。'))
    },
  })

  const rollbackMutation = useMutation({
    mutationFn: (revNo: number) => rollbackPreset(preset.domain, revNo),
    onSuccess: async () => {
      setErrorMsg(null)
      notifySaved('已恢复至选定的历史配置并生效。')
      await queryClient.invalidateQueries({ queryKey: ['presets'] })
      await queryClient.invalidateQueries({ queryKey: ['system', 'overview'] })
    },
    onError: (err) => {
      setErrorMsg(errorText(err, '恢复历史记录失败。'))
    },
  })

  const recomputeMutation = useMutation({
    mutationFn: recomputeWashing,
    onSuccess: (r) => {
      notify({
        kind: 'ok',
        text: `已重算 ${r.scanned} 个文件，${r.changed} 个分数变化，待洗版 ${r.pending_before} → ${r.pending_after}。`,
      })
    },
    onError: (err) => {
      setErrorMsg(errorText(err, '重算存量失败。'))
    },
  })

  /** Changed washing rules leave stored scores stale, so offer to recompute them. */
  function notifySaved(text: string) {
    notify({
      kind: 'ok',
      text,
      action:
        preset.domain === 'washing' ? { label: '重算存量', onClick: () => recomputeMutation.mutate() } : undefined,
    })
  }

  function handleSave() {
    setErrorMsg(null)
    saveMutation.mutate({
      preset_id: selectedPresetId,
      inheritance_mode: 'linked',
      override_patch: computedPatch,
      change_summary: summary.trim() || undefined,
    })
  }

  function handleResetToOfficial() {
    if (!selectedOfficial) return
    setDraftConfig(cloneConfigObj(selectedOfficial.config))
    setErrorMsg(null)
  }

  const classifyPreview =
    preset.domain === 'classify' ? previewClassifyLibraries(draftConfig, '/media') : []

  return (
    <motion.section
      key={preset.domain}
      initial={{ opacity: 0, y: 6 }}
      animate={{ opacity: 1, y: 0 }}
      transition={{ duration: 0.18 }}
      className="mrd-surface rounded-[24px] p-5 sm:p-7"
    >
      <div className="flex flex-wrap items-start justify-between gap-3">
        <div>
          <div className="flex flex-wrap items-center gap-2">
            <h2 className="text-base font-semibold tracking-tight">{preset.display_name}</h2>
            <span
              className="rounded-full px-2.5 py-0.5 text-[11px] font-medium"
              style={{
                backgroundColor: isCustomizedFromBase ? 'var(--mrd-accent-soft)' : 'var(--mrd-bg-subtle)',
                color: isCustomizedFromBase ? 'var(--mrd-accent)' : 'var(--mrd-text-secondary)',
              }}
            >
              {isCustomizedFromBase ? '已自定义参数' : '官方默认方案'}
            </span>
          </div>
          <p className="mt-1 text-xs" style={{ color: 'var(--mrd-text-secondary)' }}>
            {preset.description}
          </p>
        </div>

        <div className="flex flex-wrap items-center gap-2">
          {isCustomizedFromBase && (
            <Button onClick={handleResetToOfficial}>
              <RefreshIcon size={13} />
              <span>恢复默认参数</span>
            </Button>
          )}
          {preset.domain === 'classify' && (
            <LinkButton variant="tonal" to="/libraries">
              <span>去媒体库页同步这 {classifyPreview.length} 个细分库</span>
              <ArrowRightIcon size={13} />
            </LinkButton>
          )}
        </div>
      </div>

      {/* Official Recommended Presets Switcher */}
      <div className="mt-5">
        <p className="mb-2.5 text-xs font-semibold" style={{ color: 'var(--mrd-text-secondary)' }}>
          1. 选择推荐基础方案
        </p>
        <PresetOptionGrid
          options={preset.options}
          selectedId={selectedPresetId}
          onSelect={(opt) => {
            setSelectedPresetId(opt.id)
            setDraftConfig(cloneConfigObj(opt.config))
            setErrorMsg(null)
          }}
        />
      </div>

      {/* Domain-Specific Visual Parameter Editor */}
      <div className="mt-6 border-t pt-5" style={{ borderColor: 'var(--mrd-border-subtle)' }}>
        <p className="mb-3.5 text-xs font-semibold" style={{ color: 'var(--mrd-text-secondary)' }}>
          2. 可视化精细调整参数
        </p>

        {preset.domain === 'naming' && (
          <NamingVisualEditor config={draftConfig} onChange={setDraftConfig} />
        )}
        {preset.domain === 'classify' && (
          <ClassifyVisualEditor config={draftConfig} onChange={setDraftConfig} />
        )}
        {preset.domain === 'washing' && (
          <WashingVisualEditor config={draftConfig} onChange={setDraftConfig} />
        )}
        {preset.domain === 'p115_guard' && (
          <P115GuardVisualEditor config={draftConfig} onChange={setDraftConfig} />
        )}
      </div>

      {errorMsg && (
        <div
          className="mt-5 rounded-xl px-3.5 py-2 text-xs font-medium"
          style={{ backgroundColor: 'var(--mrd-danger-soft)', color: 'var(--mrd-danger)' }}
        >
          {errorMsg}
        </div>
      )}

      {/* Save Bar */}
      <div
        className="mt-5 flex flex-wrap items-center justify-between gap-3 rounded-2xl border p-3.5"
        style={{
          backgroundColor: 'var(--mrd-bg-subtle)',
          borderColor: 'var(--mrd-border-subtle)',
        }}
      >
        <input
          type="text"
          value={summary}
          onChange={(e) => setSummary(e.target.value)}
          placeholder="可选：写一句修改备注（例如：放宽剧集体积限制或调整华语电影规则）"
          className="mrd-input flex-1 text-xs sm:min-w-72"
        />
        <Button variant="primary" onClick={handleSave} disabled={saveMutation.isPending}>
          {saveMutation.isPending ? '正在验证并保存…' : '保存更改'}
        </Button>
      </div>

      {/* Collapsible Revision History */}
      <div className="mt-5 border-t pt-4" style={{ borderColor: 'var(--mrd-border-subtle)' }}>
        <button
          type="button"
          onClick={() => setHistoryOpen((prev) => !prev)}
          className="flex w-full cursor-pointer items-center justify-between text-xs font-medium"
          style={{ color: 'var(--mrd-text-secondary)' }}
        >
          <span className="inline-flex items-center gap-1.5">
            <HistoryIcon size={14} />
            <span>变更记录与一键撤销</span>
          </span>
          <ChevronDownIcon
            size={14}
            className={`transition-transform ${historyOpen ? 'rotate-180' : ''}`}
          />
        </button>

        {historyOpen && (
          <div className="mt-3 max-h-56 space-y-2 overflow-y-auto">
            {(revisionsQuery.data ?? []).map((rev) => {
              const matchedOpt = preset.options.find((o) => o.id === rev.preset_id)
              const isCurrent = rev.revision_no === preset.current_revision
              const revDate = new Date(rev.created_at).toLocaleString()
              return (
                <div
                  key={rev.revision_no}
                  className="flex flex-wrap items-center justify-between gap-3 rounded-xl px-3.5 py-2.5 text-xs"
                  style={{ backgroundColor: 'var(--mrd-bg-subtle)' }}
                >
                  <div className="space-y-0.5">
                    <p className="font-medium">
                      {rev.change_summary || matchedOpt?.title || rev.preset_id}
                    </p>
                    <p className="text-[11px]" style={{ color: 'var(--mrd-text-tertiary)' }}>
                      {matchedOpt?.title ?? rev.preset_id} · {revDate}
                    </p>
                  </div>
                  {isCurrent ? (
                    <span
                      className="rounded-full px-2.5 py-0.5 text-[10px] font-medium"
                      style={{ backgroundColor: 'var(--mrd-success-soft)', color: 'var(--mrd-success)' }}
                    >
                      当前生效
                    </span>
                  ) : (
                    <Button
                      variant="tonal"
                      size="sm"
                      disabled={rollbackMutation.isPending}
                      onClick={() => rollbackMutation.mutate(rev.revision_no)}
                    >
                      恢复至此记录
                    </Button>
                  )}
                </div>
              )
            })}
          </div>
        )}
      </div>
    </motion.section>
  )
}
