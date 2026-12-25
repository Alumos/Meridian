import { useState, type DragEvent, type ReactNode } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { AnimatePresence, motion } from 'motion/react'
import { Button } from '../components/Button'
import { Segmented } from '../components/Segmented'
import { Switch } from '../components/Switch'
import { Dialog } from '../components/Dialog'
import { AppShell } from '../components/AppShell'
import { GlassSelect } from '../components/GlassSelect'
import { PluginInfoTab, isSafeHttpsUrl } from '../components/PluginInfoTab'
import { PluginMarketModal } from '../components/PluginMarketModal'
import { PluginPointsPanel, pluginPointsKey } from '../components/PluginPointsPanel'
import { PluginQrLogin, type QrLoginSpec } from '../components/PluginQrLogin'
import { ShareLinksPanel } from '../components/ShareLinksPanel'
import { WEEKDAY_OPTIONS, fieldVisible } from '../components/workflow/graph'
import { copyToClipboard, errorText } from '../lib/format'
import {
  ActivityIcon,
  ArrowDownIcon,
  ArrowLeftIcon,
  ArrowRightIcon,
  ArrowUpIcon,
  BellIcon,
  ChevronDownIcon,
  ClapperboardIcon,
  CloudIcon,
  CompassIcon,
  EditIcon,
  FilmIcon,
  GripVerticalIcon,
  HardDriveIcon,
  HistoryIcon,
  PlayIcon,
  PlusIcon,
  PuzzleIcon,
  SearchIcon,
  SparklesIcon,
  TrashIcon,
  XIcon,
} from '../components/Icons'
import {
  activeBadgesKey,
  activeThemeKey,
  fetchDanmakuClientEndpoint,
  rotateDanmakuClientToken,
  bootstrapSamplePlugins,
  createPluginClone,
  deletePluginInstance,
  fetchPluginDriveFootprint,
  fetchPluginMarket,
  fetchPlugins,
  updatePluginInstance,
  updatePluginLayout,
  runPluginAction,
  uninstallPluginPackage,
  validateShares,
  SHARE_DIRECT_PLUGIN_ID,
  type PluginGroupMode,
  type PluginInstanceRecord,
  type PluginPageLayout,
  type PluginPackageRecord,
  type PluginsOverviewResponse,
  type SessionUserInfo,
} from '../lib/api'

// ---------- SDUI schema (DOC-05 §3.1) ----------

interface SduiField {
  type: string
  key: string
  label: string
  required?: boolean
  default?: unknown
  options?: { value: string; label: string }[]
  placeholder?: string
  vault_secret?: string
  visible_when?: { key: string; in: string[] }
}

interface SduiAction {
  id: string
  label: string
  style?: string
}

interface SduiLink {
  label: string
  url: string
}

interface SduiTab {
  id: string
  label: string
  action: string
}

interface SduiSection {
  title: string
  fields?: SduiField[]
  actions?: SduiAction[]
  links?: SduiLink[]
  /** Action returning the account's points and their history. */
  points_action?: string
  qr_login?: QrLoginSpec
}

const SUPPORTED_FIELD_TYPES = new Set(['text_input', 'number_input', 'toggle', 'select', 'secret_input', 'schedule'])

function asRecord(value: unknown): Record<string, unknown> | null {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : null
}

function readSections(pkg?: PluginPackageRecord): SduiSection[] {
  const sdui = asRecord(pkg?.manifest?.sdui)
  return Array.isArray(sdui?.sections) ? (sdui.sections as SduiSection[]) : []
}

function readTabs(pkg?: PluginPackageRecord): SduiTab[] {
  const sdui = asRecord(pkg?.manifest?.sdui)
  if (!Array.isArray(sdui?.tabs)) return []
  return sdui.tabs.filter(
    (t): t is SduiTab =>
      Boolean(t && typeof t === 'object') &&
      typeof (t as SduiTab).id === 'string' &&
      typeof (t as SduiTab).label === 'string' &&
      typeof (t as SduiTab).action === 'string',
  )
}

function readDescription(pkg?: PluginPackageRecord): string {
  const plugin = asRecord(pkg?.manifest?.plugin)
  return typeof plugin?.description === 'string' ? plugin.description : ''
}

function initialDraft(sections: SduiSection[], config: Record<string, unknown>) {
  const draft: Record<string, unknown> = {}
  for (const section of sections) {
    for (const field of section.fields ?? []) {
      if (field.type === 'secret_input') continue
      draft[field.key] = field.key in config ? config[field.key] : field.default ?? defaultFor(field.type)
    }
  }
  return { ...config, ...draft }
}

function defaultFor(type: string): unknown {
  if (type === 'toggle') return false
  if (type === 'number_input') return 0
  if (type === 'schedule') return { mode: 'off' }
  return ''
}

// ---------- Presentation helpers ----------

const CAPABILITY_ICONS: Record<string, (size: number) => ReactNode> = {
  search: (s) => <SearchIcon size={s} />,
  notifier: (s) => <BellIcon size={s} />,
  browse: (s) => <CompassIcon size={s} />,
  metadata: (s) => <FilmIcon size={s} />,
  'storage-driver': (s) => <CloudIcon size={s} />,
  'cloud-drive': (s) => <CloudIcon size={s} />,
  'subtitle-danmaku': (s) => <ClapperboardIcon size={s} />,
  downloader: (s) => <HardDriveIcon size={s} />,
  naming: (s) => <EditIcon size={s} />,
  theme: (s) => <SparklesIcon size={s} />,
  task: (s) => <HistoryIcon size={s} />,
  'event-hook': (s) => <ActivityIcon size={s} />,
}

function PluginGlyph({ capabilities, size = 20 }: { capabilities: string[]; size?: number }) {
  const render = CAPABILITY_ICONS[capabilities[0] ?? '']
  return <>{render ? render(size) : <PuzzleIcon size={size} />}</>
}

function sourceLabel(status: string, manifest?: Record<string, unknown>) {
  const repository = asRecord(manifest?.market)?.repository
  if (typeof repository === 'string') return repository
  if (status === 'official') return 'Meridian 官方'
  if (status === 'community_verified') return '社区（已验证）'
  return '未验证来源'
}

const DEFAULT_LAYOUT: PluginPageLayout = { group_mode: 'status', order: [], groups: [] }
const GROUP_MODES: { value: PluginGroupMode; label: string }[] = [
  { value: 'status', label: '按状态' },
  { value: 'capability', label: '按功能' },
  { value: 'custom', label: '自定义分组' },
]
const CAPABILITY_ORDER = [
  'search', 'browse', 'downloader', 'notifier', 'task', 'subtitle-danmaku',
  'cloud-drive', 'storage-driver', 'metadata', 'naming', 'event-hook', 'theme', 'other',
]

interface PluginSection {
  key: string
  title: string
  members: PluginInstanceRecord[]
  groupName?: string
}

function compareByLayout(instances: PluginInstanceRecord[], order: string[]) {
  const ranks = new Map(order.map((id, index) => [id, index]))
  // Stable sort keeps the server order for instances not yet ranked.
  return instances.toSorted((a, b) =>
    Number(b.enabled) - Number(a.enabled) ||
    (ranks.get(a.id) ?? Infinity) - (ranks.get(b.id) ?? Infinity),
  )
}

function reorderSubset(allIds: string[], subsetIds: string[], fromId: string, toId: string) {
  const from = subsetIds.indexOf(fromId)
  const to = subsetIds.indexOf(toId)
  if (from < 0 || to < 0 || from === to) return allIds
  const slots = new Set(subsetIds)
  const next = [...subsetIds]
  next.splice(from, 1)
  next.splice(to, 0, fromId)
  let slot = 0
  return allIds.map((id) => slots.has(id) ? next[slot++] : id)
}

function cleanLayout(layout: PluginPageLayout, validIds: Set<string>): PluginPageLayout {
  return {
    ...layout,
    order: layout.order.filter((id) => validIds.has(id)),
    groups: layout.groups.map((group) => ({
      ...group,
      instance_ids: group.instance_ids.filter((id) => validIds.has(id)),
    })),
  }
}

function pluginSections(
  instances: PluginInstanceRecord[],
  layout: PluginPageLayout,
  groupById: Map<string, string>,
  catalog: PluginsOverviewResponse['runtime_info']['capabilities_catalog'],
  showUngrouped: boolean,
): PluginSection[] {
  if (layout.group_mode === 'custom') {
    const sections = layout.groups.map(({ name }) => ({
      key: `group:${name}`, title: name, groupName: name,
      members: instances.filter((inst) => groupById.get(inst.id) === name),
    }))
    const ungrouped = instances.filter((inst) => !groupById.has(inst.id))
    return ungrouped.length || showUngrouped
      ? [...sections, { key: 'ungrouped', title: '未分组', members: ungrouped }]
      : sections
  }
  if (layout.group_mode === 'capability') {
    const labels = new Map(catalog.map(({ id, label }) => [id, label]))
    return CAPABILITY_ORDER.map((key) => ({
      key, title: labels.get(key) ?? '其他',
      members: instances.filter(({ capabilities: [cap] }) =>
        (CAPABILITY_ORDER.includes(cap) ? cap : 'other') === key,
      ),
    })).filter(({ members }) => members.length > 0)
      .sort((a, b) => Number(b.members[0].enabled) - Number(a.members[0].enabled))
  }
  return [
    { key: 'enabled', title: '已启用', members: instances.filter((inst) => inst.enabled) },
    { key: 'disabled', title: '未启用', members: instances.filter((inst) => !inst.enabled) },
  ].filter(({ members }) => members.length > 0)
}

// ---------- Page ----------

export function PluginsPage({ user, openPlugin }: { user: SessionUserInfo; openPlugin?: string }) {
  const queryClient = useQueryClient()
  const [openId, setOpenId] = useState<string | null>(null)
  const [pageError, setPageError] = useState<string | null>(null)
  const [marketOpen, setMarketOpen] = useState(false)
  const [sortMode, setSortMode] = useState(false)
  const [newGroup, setNewGroup] = useState<string | null>(null)
  const [dragId, setDragId] = useState<string | null>(null)
  const [dropTargetId, setDropTargetId] = useState<string | null>(null)

  const pluginsQuery = useQuery({ queryKey: ['plugins'], queryFn: fetchPlugins })
  const marketQuery = useQuery({ queryKey: ['plugin-market'], queryFn: fetchPluginMarket, staleTime: 60_000 })
  const updatesByPluginId = new Map<string, string>()
  for (const item of marketQuery.data?.plugins ?? []) {
    if (item.update_available && !item.incompatible && !updatesByPluginId.has(item.id)) {
      updatesByPluginId.set(item.id, item.version)
    }
  }
  const updateCount = updatesByPluginId.size
  const packages = pluginsQuery.data?.packages ?? []
  const instances = pluginsQuery.data?.instances ?? []
  const [deepLinked, setDeepLinked] = useState(false)
  const linkedId = openPlugin ? instances.find((i) => i.plugin_id === openPlugin)?.id : undefined
  if (!deepLinked && linkedId) {
    setDeepLinked(true)
    setOpenId(linkedId)
  }
  const packageById = new Map(packages.map((p) => [p.id, p]))
  const layout = pluginsQuery.data?.layout ?? DEFAULT_LAYOUT
  const sorted = compareByLayout(instances, layout.order)
  const byId = new Map(instances.map((inst) => [inst.id, inst]))
  const groupById = new Map(layout.groups.flatMap(({ name, instance_ids }) => instance_ids.map((id) => [id, name] as const)))
  const custom = layout.group_mode === 'custom'
  const groupOptions = [{ value: '', label: '未分组' }, ...layout.groups.map(({ name }) => ({ value: name, label: name }))]
  const sections = pluginSections(
    sorted, layout, groupById, pluginsQuery.data?.runtime_info.capabilities_catalog ?? [],
    dragId !== null && groupById.has(dragId),
  )

  function replaceLayout(next: PluginPageLayout) {
    queryClient.setQueryData<PluginsOverviewResponse>(['plugins'], (prev) => prev && { ...prev, layout: next })
  }

  const layoutMutation = useMutation({
    mutationFn: updatePluginLayout,
    onMutate: async (next) => {
      await queryClient.cancelQueries({ queryKey: ['plugins'] })
      const previous = queryClient.getQueryData<PluginsOverviewResponse>(['plugins'])?.layout ?? DEFAULT_LAYOUT
      replaceLayout(next)
      return previous
    },
    onError: (err, _next, previous) => {
      if (previous) replaceLayout(previous)
      setPageError(errorText(err, '保存插件布局失败'))
    },
    onSuccess: replaceLayout,
  })
  const savingLayout = layoutMutation.isPending

  function saveLayout(next: PluginPageLayout) {
    if (savingLayout) return
    setPageError(null)
    layoutMutation.mutate(cleanLayout(next, new Set(byId.keys())))
  }

  function moveCard(section: PluginSection, from: PluginInstanceRecord, to?: PluginInstanceRecord) {
    const fromGroup = groupById.get(from.id)
    if (custom && fromGroup !== section.groupName) {
      const order = sorted.map(({ id }) => id)
      if (to && from.enabled === to.enabled) {
        order.splice(order.indexOf(from.id), 1)
        order.splice(order.indexOf(to.id), 0, from.id)
      }
      saveLayout({
        ...layout,
        order,
        groups: layout.groups.map((group) => ({
          ...group,
          instance_ids: group.name === section.groupName
            ? [...group.instance_ids, from.id]
            : group.instance_ids.filter((id) => id !== from.id),
        })),
      })
    } else if (to && from.id !== to.id && from.enabled === to.enabled && section.members.some(({ id }) => id === from.id)) {
      const subset = section.members.filter((inst) => inst.enabled === from.enabled).map(({ id }) => id)
      saveLayout({ ...layout, order: reorderSubset(sorted.map(({ id }) => id), subset, from.id, to.id) })
    }
  }

  function moveGroup(name: string, direction: -1 | 1) {
    const groups = [...layout.groups]
    const at = groups.findIndex((group) => group.name === name)
    const to = at + direction
    if (to < 0 || to >= groups.length) return
    const [moved] = groups.splice(at, 1)
    groups.splice(to, 0, moved)
    saveLayout({ ...layout, groups })
  }

  function stopDrag() {
    setDragId(null)
    setDropTargetId(null)
  }

  function dragTarget(event: DragEvent<HTMLElement>, key: string) {
    event.preventDefault()
    event.stopPropagation()
    event.dataTransfer.dropEffect = 'move'
    setDropTargetId(key)
  }

  function dropCard(event: DragEvent<HTMLElement>, section: PluginSection, to?: PluginInstanceRecord) {
    event.preventDefault()
    event.stopPropagation()
    const from = dragId === null ? undefined : byId.get(dragId)
    if (from && event.dataTransfer.getData('text/plain') === from.id) moveCard(section, from, to)
    stopDrag()
  }

  function replaceInstance(updated: PluginInstanceRecord) {
    void queryClient.invalidateQueries({ queryKey: activeThemeKey })
    void queryClient.invalidateQueries({ queryKey: activeBadgesKey })
    queryClient.setQueryData<PluginsOverviewResponse>(['plugins'], (prev) =>
      prev
        ? { ...prev, instances: prev.instances.map((i) => (i.id === updated.id ? updated : i)) }
        : prev,
    )
  }

  const toggleMutation = useMutation({
    mutationFn: ({ id, enabled }: { id: string; enabled: boolean }) =>
      updatePluginInstance(id, { enabled }),
    onSuccess: replaceInstance,
    onError: (err) => setPageError(errorText(err, '切换插件状态失败')),
  })

  const installMutation = useMutation({
    mutationFn: bootstrapSamplePlugins,
    onSuccess: () => void queryClient.invalidateQueries({ queryKey: ['plugins'] }),
    onError: (err) => setPageError(errorText(err, '安装内置插件失败')),
  })

  const openInstance = instances.find((i) => i.id === openId) ?? null

  return (
    <AppShell
      user={user}
      title="插件中心"
      headerActions={
        <Button onClick={() => setMarketOpen(true)}>
          <PuzzleIcon size={14} />
          <span>插件仓库</span>
          {updateCount > 0 && (
            <span className="rounded-full bg-[var(--mrd-accent)] px-1.5 py-0.5 text-[10px] font-semibold text-white">
              {updateCount} 个更新
            </span>
          )}
        </Button>
      }
    >
      {pageError && (
        <div
          className="mb-4 flex items-center justify-between gap-3 rounded-2xl px-4 py-2.5 text-xs"
          style={{ backgroundColor: 'var(--mrd-danger-soft)', color: 'var(--mrd-danger)' }}
        >
          <span>{pageError}</span>
          <button type="button" onClick={() => setPageError(null)} className="cursor-pointer" aria-label="关闭">
            <XIcon size={14} />
          </button>
        </div>
      )}

      {pluginsQuery.isLoading ? (
        <div className="grid gap-4 sm:grid-cols-2 xl:grid-cols-3">
          {[0, 1, 2].map((n) => (
            <div key={n} className="mrd-surface h-[132px] animate-pulse rounded-[22px]" />
          ))}
        </div>
      ) : instances.length === 0 ? (
        <div className="mrd-surface flex flex-col items-center gap-3 rounded-[24px] p-10">
          <PuzzleIcon size={28} style={{ color: 'var(--mrd-accent)' }} />
          <Button variant="primary" disabled={installMutation.isPending} onClick={() => installMutation.mutate()}>
            {installMutation.isPending ? '正在安装…' : '安装内置插件'}
          </Button>
        </div>
      ) : (
        <motion.div initial={{ opacity: 0, y: 8 }} animate={{ opacity: 1, y: 0 }} transition={{ duration: 0.2 }} className="space-y-5">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <Segmented
              label="插件分组方式"
              value={layout.group_mode}
              disabled={savingLayout}
              onChange={(value) => {
                setNewGroup(null)
                saveLayout({ ...layout, group_mode: value })
              }}
              options={GROUP_MODES}
            />
            <div className="flex items-center gap-1">
              {custom && (
                <Button variant="ghost" size="sm" disabled={savingLayout || layout.groups.length >= 32} onClick={() => setNewGroup('')}>
                  <PlusIcon size={14} /> 新建分组
                </Button>
              )}
              <Button variant="ghost" size="sm" aria-pressed={sortMode} onClick={() => setSortMode((on) => !on)}>
                <GripVerticalIcon size={14} /> {sortMode ? '完成' : '排序'}
              </Button>
            </div>
          </div>
          {custom && newGroup !== null && (
            <form className="flex flex-wrap items-center gap-2" onSubmit={(event) => {
              event.preventDefault()
              const name = newGroup.trim()
              if (!name || savingLayout || layout.groups.length >= 32) return
              if (layout.groups.some((group) => group.name === name)) {
                setPageError('分组名称不能重复')
                return
              }
              saveLayout({ ...layout, groups: [...layout.groups, { name, instance_ids: [] }] })
              setNewGroup(null)
            }}>
              <input value={newGroup} maxLength={32} onChange={(event) => setNewGroup(event.target.value)} className="mrd-input w-52" aria-label="分组名称" placeholder="例如：追番常用" />
              <Button variant="ghost" size="sm" type="submit" disabled={savingLayout || !newGroup.trim()}>添加</Button>
              <Button variant="ghost" size="sm" onClick={() => setNewGroup(null)}>取消</Button>
            </form>
          )}
          {sections.map((section) => {
            const groupIndex = layout.groups.findIndex(({ name }) => name === section.groupName)
            const dragInstance = dragId === null ? undefined : byId.get(dragId)
            const acceptsGroupDrop = custom && !!dragInstance && groupById.get(dragInstance.id) !== section.groupName
            const isGroupTarget = dropTargetId === `section:${section.key}`
            const buckets = [section.members.filter((inst) => !inst.enabled), section.members.filter((inst) => inst.enabled)]
            return (
              <section
                key={section.key}
                className={`space-y-2 rounded-[22px] ${isGroupTarget ? 'ring-2 ring-[var(--mrd-accent)]' : ''}`}
                onDragOver={acceptsGroupDrop ? (event) => dragTarget(event, `section:${section.key}`) : undefined}
                onDragLeave={(event) => {
                  if (!event.currentTarget.contains(event.relatedTarget as Node | null) && isGroupTarget) setDropTargetId(null)
                }}
                onDrop={acceptsGroupDrop ? (event) => dropCard(event, section) : undefined}
              >
                <header className="flex flex-wrap items-center justify-between gap-2 px-1">
                  <h2 className="min-w-0 truncate text-sm font-semibold" title={section.title}>
                    {section.title} <span className="ml-1 text-xs font-normal text-[var(--mrd-text-tertiary)]">{section.members.length}</span>
                  </h2>
                  {custom && section.groupName !== undefined && (
                    <div className="flex items-center gap-0.5">
                      {layout.groups.length > 1 && (
                        <>
                          <Button variant="ghost" size="icon-sm" disabled={savingLayout || groupIndex <= 0} aria-label={`上移分组 ${section.title}`} title="上移分组" onClick={() => moveGroup(section.title, -1)}><ArrowUpIcon /></Button>
                          <Button variant="ghost" size="icon-sm" disabled={savingLayout || groupIndex === layout.groups.length - 1} aria-label={`下移分组 ${section.title}`} title="下移分组" onClick={() => moveGroup(section.title, 1)}><ArrowDownIcon /></Button>
                        </>
                      )}
                      <Button variant="ghost" size="icon-sm" disabled={savingLayout} aria-label={`解散分组 ${section.title}`} title="解散分组（保留插件）" onClick={() => saveLayout({ ...layout, groups: layout.groups.filter((group) => group.name !== section.groupName) })}><XIcon size={15} /></Button>
                    </div>
                  )}
                </header>
                {section.members.length === 0 ? (
                  <p className="rounded-xl border border-dashed border-[var(--mrd-border-strong)] px-4 py-3 text-xs text-[var(--mrd-text-secondary)]">拖入插件，或点「排序」后选择分组。</p>
                ) : (
                  <div className="grid gap-4 sm:grid-cols-2 xl:grid-cols-3">
                    {section.members.map((inst) => {
                      const bucket = buckets[Number(inst.enabled)]
                      const at = bucket.indexOf(inst)
                      const acceptsCardDrop = !!dragInstance && dragInstance.id !== inst.id && (acceptsGroupDrop || bucket.includes(dragInstance))
                      return (
                        <PluginCard
                          key={inst.id}
                          instance={inst}
                          description={readDescription(packageById.get(inst.package_id))}
                          updateVersion={updatesByPluginId.get(inst.plugin_id)}
                          onOpenMarket={() => setMarketOpen(true)}
                          onOpen={() => setOpenId(inst.id)}
                          onToggle={(enabled) => toggleMutation.mutate({ id: inst.id, enabled })}
                          groupLabel={custom ? undefined : groupById.get(inst.id)}
                          sortMode={sortMode}
                          dragProps={{
                            draggable: !savingLayout,
                            onDragStart: (event) => {
                              if ((event.target as Element).closest('[data-no-drag]')) {
                                event.preventDefault()
                                return
                              }
                              event.dataTransfer.setData('text/plain', inst.id)
                              event.dataTransfer.effectAllowed = 'move'
                              setDragId(inst.id)
                            },
                            onDragEnd: stopDrag,
                            onDragOver: acceptsCardDrop ? (event) => dragTarget(event, inst.id) : undefined,
                            onDragLeave: (event) => {
                              if (dropTargetId === inst.id && !event.currentTarget.contains(event.relatedTarget as Node | null)) setDropTargetId(null)
                            },
                            onDrop: acceptsCardDrop ? (event) => dropCard(event, section, inst) : undefined,
                          }}
                          dropTarget={dropTargetId === inst.id}
                          sortControls={sortMode && (
                            <>
                              <Button variant="ghost" size="icon-sm" disabled={savingLayout || at === 0} aria-label={`前移 ${inst.display_name}`} title="前移" onClick={() => moveCard(section, inst, bucket[at - 1])}><ArrowLeftIcon /></Button>
                              <Button variant="ghost" size="icon-sm" disabled={savingLayout || at === bucket.length - 1} aria-label={`后移 ${inst.display_name}`} title="后移" onClick={() => moveCard(section, inst, bucket[at + 1])}><ArrowRightIcon /></Button>
                              {custom && (
                                <fieldset disabled={savingLayout} className="min-w-0 flex-1">
                                  <GlassSelect
                                    size="sm"
                                    value={section.groupName ?? ''}
                                    options={groupOptions}
                                    ariaLabel={`${inst.display_name}的分组`}
                                    onChange={(name) => moveCard({ key: '', title: '', members: [], groupName: name || undefined }, inst)}
                                  />
                                </fieldset>
                              )}
                            </>
                          )}
                        />
                      )
                    })}
                  </div>
                )}
              </section>
            )
          })}
        </motion.div>
      )}

      <AnimatePresence>{marketOpen && <PluginMarketModal onClose={() => setMarketOpen(false)} />}</AnimatePresence>

      <AnimatePresence>
        {openInstance && (
          <PluginDetailModal
            key={openInstance.id}
            instance={openInstance}
            pkg={packageById.get(openInstance.package_id)}
            siblingCount={instances.filter((i) => i.package_id === openInstance.package_id).length}
            secretsSet={pluginsQuery.data?.secrets_set[openInstance.id] ?? []}
            onSecretsSaved={() => void queryClient.invalidateQueries({ queryKey: ['plugins'] })}
            onClose={() => setOpenId(null)}
            onUpdated={replaceInstance}
            onToggle={(enabled) => toggleMutation.mutate({ id: openInstance.id, enabled })}
            onCreated={(created) => {
              void queryClient.invalidateQueries({ queryKey: activeThemeKey })
              void queryClient.invalidateQueries({ queryKey: activeBadgesKey })
              queryClient.setQueryData<PluginsOverviewResponse>(['plugins'], (prev) =>
                prev ? { ...prev, instances: [...prev.instances, created] } : prev,
              )
              setOpenId(created.id)
            }}
            onDeleted={() => {
              void queryClient.invalidateQueries({ queryKey: activeThemeKey })
              void queryClient.invalidateQueries({ queryKey: activeBadgesKey })
              setOpenId(null)
              // Removing a drive takes its library entries along.
              if (openInstance.capabilities.includes('cloud-drive')) void queryClient.invalidateQueries()
              else void queryClient.invalidateQueries({ queryKey: ['plugins'] })
            }}
          />
        )}
      </AnimatePresence>
    </AppShell>
  )
}

function PluginCard({
  instance,
  description,
  updateVersion,
  onOpenMarket,
  onOpen,
  onToggle,
  groupLabel,
  sortMode,
  dragProps,
  dropTarget,
  sortControls,
}: {
  instance: PluginInstanceRecord
  description: string
  updateVersion?: string
  onOpenMarket?: () => void
  onOpen: () => void
  onToggle: (enabled: boolean) => void
  groupLabel?: string
  sortMode: boolean
  dragProps: Pick<React.HTMLAttributes<HTMLElement>, 'draggable' | 'onDragStart' | 'onDragEnd' | 'onDragOver' | 'onDragLeave' | 'onDrop'>
  dropTarget: boolean
  sortControls: ReactNode
}) {
  return (
    <article
      {...dragProps}
      className={`mrd-surface group relative flex flex-col gap-3 rounded-[22px] p-5 transition-transform ${sortMode ? '' : 'hover:-translate-y-0.5'} ${dropTarget ? 'ring-2 ring-[var(--mrd-accent)]' : ''}`}
    >
      {!sortMode && (
        <button type="button" aria-label={`打开 ${instance.display_name} 的设置`} className="absolute inset-0 cursor-pointer rounded-[22px]" onClick={onOpen} />
      )}
      <div className="pointer-events-none relative flex items-start justify-between gap-3">
        <div
          className="flex h-11 w-11 items-center justify-center rounded-2xl transition-opacity"
          style={{
            backgroundColor: 'var(--mrd-accent-soft)',
            color: 'var(--mrd-accent)',
            opacity: instance.enabled ? 1 : 0.5,
          }}
        >
          <PluginGlyph capabilities={instance.capabilities} />
        </div>
        <div className="flex items-center gap-2">
          <GripVerticalIcon className={`text-[var(--mrd-text-tertiary)] ${sortMode ? '' : 'opacity-0 group-hover:opacity-100'}`} />
          <div data-no-drag className="pointer-events-auto" onDragStart={(event) => event.preventDefault()}>
            <Switch checked={instance.enabled} onChange={onToggle} label={`${instance.enabled ? '停用' : '启用'}${instance.display_name}`} />
          </div>
        </div>
      </div>
      <div className="pointer-events-none relative min-w-0 space-y-1">
        <h3 className="truncate text-sm font-semibold">{instance.display_name}</h3>
        {updateVersion && (
          <button
            type="button"
            data-no-drag
            className="pointer-events-auto cursor-pointer rounded-full bg-[var(--mrd-accent-soft)] px-2 py-0.5 text-[11px] font-medium text-[var(--mrd-accent)]"
            onDragStart={(event) => event.preventDefault()}
            onClick={(event) => {
              event.stopPropagation()
              onOpenMarket?.()
            }}
          >
            可更新 {updateVersion}
          </button>
        )}
        {groupLabel && <span className="block w-fit max-w-full truncate rounded-full bg-[var(--mrd-bg-subtle)] px-2 py-0.5 text-[11px] text-[var(--mrd-text-secondary)]">{groupLabel}</span>}
        <p className="line-clamp-2 text-xs leading-relaxed" style={{ color: 'var(--mrd-text-secondary)' }}>
          {description}
        </p>
      </div>
      {sortControls && (
        <div data-no-drag className="mt-auto flex items-center gap-1" onDragStart={(event) => event.preventDefault()} onClick={(event) => event.stopPropagation()}>
          {sortControls}
        </div>
      )}
    </article>
  )
}

// ---------- Detail sub-window ----------

function PluginDetailModal({
  instance,
  pkg,
  siblingCount,
  secretsSet,
  onSecretsSaved,
  onClose,
  onUpdated,
  onToggle,
  onCreated,
  onDeleted,
}: {
  instance: PluginInstanceRecord
  pkg?: PluginPackageRecord
  siblingCount: number
  secretsSet: string[]
  onSecretsSaved: () => void
  onClose: () => void
  onUpdated: (inst: PluginInstanceRecord) => void
  onToggle: (enabled: boolean) => void
  onCreated: (inst: PluginInstanceRecord) => void
  onDeleted: () => void
}) {
  const sections = readSections(pkg)
  const customTabs = readTabs(pkg)
  const [name, setName] = useState(instance.display_name)
  const [draft, setDraft] = useState(() => initialDraft(sections, instance.config_json))
  const [secretDraft, setSecretDraft] = useState<Record<string, string>>({})
  const [savedNote, setSavedNote] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [showInfo, setShowInfo] = useState(false)
  const [confirmDelete, setConfirmDelete] = useState(false)
  const pointsAction = sections.find((s) => s.points_action)?.points_action
  const recordsLabel = instance.plugin_id === SHARE_DIRECT_PLUGIN_ID ? '分享记录' : pointsAction ? '积分' : null
  const [tab, setTab] = useState<string>('settings')
  const tabOptions = [
    { value: 'settings', label: '插件设置' },
    ...customTabs.map((t) => ({ value: `custom:${t.id}`, label: t.label })),
    ...(recordsLabel ? [{ value: 'records', label: recordsLabel }] : []),
  ]
  const activeCustomTab = customTabs.find((t) => `custom:${t.id}` === tab) ?? null

  const secretUpdates = Object.fromEntries(
    Object.entries(secretDraft).filter(([, v]) => v.trim() !== ''),
  )
  const dirty =
    name.trim() !== instance.display_name ||
    Object.keys(secretUpdates).length > 0 ||
    JSON.stringify(draft) !== JSON.stringify(initialDraft(sections, instance.config_json))

  const saveMutation = useMutation({
    mutationFn: () =>
      updatePluginInstance(instance.id, {
        display_name: name.trim() || undefined,
        config_json: draft,
        secrets: Object.keys(secretUpdates).length > 0 ? secretUpdates : undefined,
      }),
    onSuccess: (updated) => {
      onUpdated(updated)
      if (Object.keys(secretUpdates).length > 0) {
        setSecretDraft({})
        onSecretsSaved()
      }
      setError(null)
      setSavedNote(true)
      window.setTimeout(() => setSavedNote(false), 1800)
    },
    onError: (err) => setError(errorText(err, '保存设置失败')),
  })

  const cloneMutation = useMutation({
    mutationFn: () =>
      createPluginClone(instance.package_id, {
        display_name: `${instance.display_name} 副本`,
        config_json: draft,
      }),
    onSuccess: onCreated,
    onError: (err) => setError(errorText(err, '创建副本失败')),
  })

  const deleteMutation = useMutation({
    mutationFn: () => deletePluginInstance(instance.id),
    onSuccess: onDeleted,
    onError: (err) => setError(errorText(err, '移除失败')),
  })

  const fromRepository = instance.artifact_path.startsWith('package://')
  const [confirmUninstall, setConfirmUninstall] = useState(false)
  const uninstallMutation = useMutation({
    mutationFn: () => uninstallPluginPackage(instance.package_id),
    onSuccess: onDeleted,
    onError: (err) => setError(errorText(err, '卸载失败')),
  })

  const isDrive = instance.capabilities.includes('cloud-drive')
  const footprintQuery = useQuery({
    queryKey: ['plugins', 'drive-footprint', instance.id],
    queryFn: () => fetchPluginDriveFootprint(instance.id),
    enabled: isDrive && (confirmDelete || confirmUninstall),
    staleTime: 0,
  })

  const description = readDescription(pkg)

  return (
    <Dialog
      onClose={onClose}
      leading={
        <div
          className="flex h-12 w-12 shrink-0 items-center justify-center rounded-2xl"
          style={{ backgroundColor: 'var(--mrd-accent-soft)', color: 'var(--mrd-accent)' }}
        >
          <PluginGlyph capabilities={instance.capabilities} size={22} />
        </div>
      }
      title={instance.display_name}
      subtitle={description}
      actions={
        <Switch
          checked={instance.enabled}
          onChange={onToggle}
          label={instance.enabled ? '停用插件' : '启用插件'}
        />
      }
      toolbar={
        tabOptions.length > 1 ? (
          <Segmented
            tabs
            stretch
            label="插件内容"
            value={tab}
            onChange={setTab}
            options={tabOptions}
          />
        ) : null
      }
      footer={
        tab !== 'settings' ? null : (
          <>
            {isDrive && (confirmDelete || confirmUninstall) && (
              <p className="w-full text-xs" style={{ color: 'var(--mrd-danger)' }}>
                {footprintQuery.data
                  ? `会从媒体库移除 ${footprintQuery.data.titles} 部作品、${footprintQuery.data.files} 个文件，连同它们的 STRM、字幕和图片。网盘里的文件不会动。`
                  : '会移除来自这个网盘的媒体库条目，连同它们的 STRM、字幕和图片。网盘里的文件不会动。'}
              </p>
            )}
            <div className="mr-auto flex items-center gap-1.5">
              {instance.runtime !== 'builtin' &&
                (instance.manifest.plugin as { allow_clone?: boolean } | undefined)?.allow_clone !== false && (
                <Button disabled={cloneMutation.isPending} onClick={() => cloneMutation.mutate()}>
                  <PlusIcon size={13} />
                  <span>再建一份</span>
                </Button>
              )}
              {siblingCount > 1 && (
                <Button
                  variant={confirmDelete ? 'danger' : 'danger-soft'}
                  disabled={deleteMutation.isPending}
                  onClick={() => (confirmDelete ? deleteMutation.mutate() : setConfirmDelete(true))}
                  onBlur={() => setConfirmDelete(false)}
                >
                  <TrashIcon size={12} />
                  <span>{confirmDelete ? '确认移除' : '移除'}</span>
                </Button>
              )}
              {fromRepository && siblingCount <= 1 && (
                <Button
                  variant={confirmUninstall ? 'danger' : 'danger-soft'}
                  disabled={uninstallMutation.isPending}
                  onClick={() => (confirmUninstall ? uninstallMutation.mutate() : setConfirmUninstall(true))}
                  onBlur={() => setConfirmUninstall(false)}
                >
                  <TrashIcon size={12} />
                  <span>{confirmUninstall ? '确认卸载' : '卸载'}</span>
                </Button>
              )}
            </div>
            <Button
              variant="primary"
              disabled={!dirty || saveMutation.isPending}
              onClick={() => saveMutation.mutate()}
              style={savedNote ? { backgroundColor: 'var(--mrd-success)' } : undefined}
            >
              {saveMutation.isPending ? '保存中…' : savedNote ? '已保存' : '保存'}
            </Button>
          </>
        )
      }
    >
      {tab === 'records' &&
        (pointsAction ? (
          <PluginPointsPanel instanceId={instance.id} action={pointsAction} enabled={instance.enabled} />
        ) : (
          <ShareLinksPanel enabled={instance.enabled} />
        ))}

      {activeCustomTab && (
        <PluginInfoTab
          instanceId={instance.id}
          action={activeCustomTab.action}
          enabled={instance.enabled}
        />
      )}

      <div className={`space-y-5 ${tab !== 'settings' ? 'hidden' : ''}`}>
        <FieldRow label="名称">
          <input value={name} onChange={(e) => setName(e.target.value)} className="mrd-input" />
        </FieldRow>

        {sections.map((section) => (
          <section key={section.title} className="space-y-3">
            <h3 className="text-xs font-semibold" style={{ color: 'var(--mrd-text-tertiary)' }}>
              {section.title}
            </h3>
            {section.qr_login && (
              <PluginQrLogin
                instanceId={instance.id}
                enabled={instance.enabled}
                spec={section.qr_login}
                onDone={onSecretsSaved}
              />
            )}
            {(section.fields ?? [])
              .filter((f) => SUPPORTED_FIELD_TYPES.has(f.type) && fieldVisible(f, draft))
              .map((field) =>
                field.type === 'secret_input' ? (
                  <FieldRow key={field.key} label={field.label}>
                    <input
                      type="password"
                      autoComplete="new-password"
                      value={secretDraft[field.vault_secret ?? field.key] ?? ''}
                      placeholder={secretsSet.includes(field.vault_secret ?? field.key) ? '已填写' : field.placeholder}
                      onChange={(e) =>
                        setSecretDraft((prev) => ({ ...prev, [field.vault_secret ?? field.key]: e.target.value }))
                      }
                      className="mrd-input"
                    />
                  </FieldRow>
                ) : (
                  <SduiFieldInput
                    key={field.key}
                    field={field}
                    value={draft[field.key]}
                    onChange={(v) => setDraft((prev) => ({ ...prev, [field.key]: v }))}
                  />
                ),
              )}
            {(section.actions ?? []).length > 0 && (
              <div className="flex flex-wrap items-center gap-x-3 gap-y-2">
                {(section.actions ?? []).map((action) => (
                  <PluginActionPanel
                    key={action.id}
                    action={action}
                    instance={instance}
                    onError={setError}
                    beforeRun={async () => {
                      if (dirty) await saveMutation.mutateAsync()
                    }}
                  />
                ))}
              </div>
            )}
            {(section.links ?? []).filter((l) => isSafeHttpsUrl(l.url)).length > 0 && (
              <div className="flex flex-wrap items-center gap-x-4 gap-y-1.5 pt-0.5">
                {(section.links ?? [])
                  .filter((l) => isSafeHttpsUrl(l.url))
                  .map((link) => (
                    <a
                      key={link.url}
                      href={link.url}
                      target="_blank"
                      rel="noopener noreferrer"
                      className="inline-flex items-center gap-1 text-xs font-medium underline-offset-2 hover:underline"
                      style={{ color: 'var(--mrd-accent)' }}
                    >
                      <span>{link.label}</span>
                      <span aria-hidden="true">↗</span>
                    </a>
                  ))}
              </div>
            )}
          </section>
        ))}

        {instance.plugin_id === 'org.meridian.danmaku' && <DanmakuClientCard />}

        <div>
          <button
            type="button"
            onClick={() => setShowInfo((v) => !v)}
            className="inline-flex cursor-pointer items-center gap-1 text-xs font-medium"
            style={{ color: 'var(--mrd-text-tertiary)' }}
          >
            <span>详细信息</span>
            <ChevronDownIcon size={13} className={`transition-transform ${showInfo ? 'rotate-180' : ''}`} />
          </button>
          {showInfo && (
            <dl
              className="mt-2 grid grid-cols-[auto_minmax(0,1fr)] gap-x-4 gap-y-1.5 rounded-2xl p-3.5 text-xs wrap-anywhere"
              style={{ backgroundColor: 'var(--mrd-bg-subtle)' }}
            >
              <dt style={{ color: 'var(--mrd-text-tertiary)' }}>版本</dt>
              <dd>{instance.package_version}</dd>
              <dt style={{ color: 'var(--mrd-text-tertiary)' }}>来源</dt>
              <dd>{sourceLabel(instance.ed25519_sig_status, instance.manifest)}</dd>
              {instance.runtime === 'builtin' ? (
                <>
                  <dt style={{ color: 'var(--mrd-text-tertiary)' }}>形式</dt>
                  <dd>Meridian 内置功能</dd>
                </>
              ) : (
                <>
                  <dt style={{ color: 'var(--mrd-text-tertiary)' }}>可访问</dt>
                  <dd className="break-all">
                    {instance.approved_domains.length > 0 ? instance.approved_domains.join('、') : '不联网'}
                  </dd>
                </>
              )}
            </dl>
          )}
        </div>

        {!error &&
          instance.last_error &&
          instance.last_error_at &&
          (!instance.last_ok_at || instance.last_ok_at < instance.last_error_at) && (
            <p className="text-xs wrap-anywhere" style={{ color: 'var(--mrd-warning)' }}>
              上次运行失败：{instance.last_error}
            </p>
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
    </Dialog>
  )
}

function FieldRow({ label, children }: { label: string; children: ReactNode }) {
  return (
    <label className="block">
      <span className="mb-1 block text-xs font-medium" style={{ color: 'var(--mrd-text-secondary)' }}>
        {label}
      </span>
      {children}
    </label>
  )
}

function SduiFieldInput({
  field,
  value,
  onChange,
}: {
  field: SduiField
  value: unknown
  onChange: (value: unknown) => void
}) {
  if (field.type === 'toggle') {
    return (
      <div className="flex items-center justify-between gap-3">
        <span className="text-xs font-medium" style={{ color: 'var(--mrd-text-secondary)' }}>
          {field.label}
        </span>
        <Switch checked={value === true} onChange={onChange} label={field.label} />
      </div>
    )
  }
  if (field.type === 'select') {
    return (
      <FieldRow label={field.label}>
        <GlassSelect
          value={typeof value === 'string' ? value : ''}
          onChange={onChange}
          options={field.options ?? []}
          ariaLabel={field.label}
        />
      </FieldRow>
    )
  }
  if (field.type === 'schedule') {
    return (
      <FieldRow label={field.label}>
        <ScheduleInput value={asRecord(value) ?? { mode: 'off' }} onChange={onChange} label={field.label} />
      </FieldRow>
    )
  }
  if (field.type === 'number_input') {
    return (
      <FieldRow label={field.label}>
        <input
          type="number"
          value={typeof value === 'number' ? value : Number(value) || 0}
          onChange={(e) => onChange(e.target.valueAsNumber || 0)}
          className="mrd-input"
        />
      </FieldRow>
    )
  }
  return (
    <FieldRow label={field.label}>
      <input
        value={typeof value === 'string' ? value : ''}
        onChange={(e) => onChange(e.target.value)}
        required={field.required}
        placeholder={field.placeholder}
        className="mrd-input"
      />
    </FieldRow>
  )
}

const SCHEDULE_MODES = [
  { value: 'off', label: '关闭' },
  { value: 'interval', label: '每隔' },
  { value: 'daily', label: '每天' },
  { value: 'weekly', label: '每周' },
]

/** A workflow `Schedule` (`{ mode, minutes | at, weekday }`), or `{ mode: 'off' }`. */
function ScheduleInput({
  value,
  onChange,
  label,
}: {
  value: Record<string, unknown>
  onChange: (value: unknown) => void
  label: string
}) {
  const mode = typeof value.mode === 'string' ? value.mode : 'off'
  const at = typeof value.at === 'string' ? value.at : '04:00'
  const hours = Math.max(1, Math.round(Number(value.minutes ?? 360) / 60))
  const setMode = (next: string) => {
    if (next === 'interval') onChange({ mode: next, minutes: hours * 60 })
    else if (next === 'daily') onChange({ mode: next, at })
    else if (next === 'weekly') onChange({ mode: next, weekday: Number(value.weekday ?? 1), at })
    else onChange({ mode: 'off' })
  }
  return (
    <div className="flex items-center gap-2">
      <div className="w-28 shrink-0">
        <GlassSelect value={mode} onChange={setMode} options={SCHEDULE_MODES} ariaLabel={label} />
      </div>
      {mode === 'interval' && (
        <>
          <input
            type="number"
            min={1}
            max={168}
            value={hours}
            onChange={(e) => onChange({ mode, minutes: Math.min(168, Math.max(1, e.target.valueAsNumber || 1)) * 60 })}
            className="mrd-input w-24"
            aria-label="间隔小时数"
          />
          <span className="text-xs" style={{ color: 'var(--mrd-text-secondary)' }}>
            小时
          </span>
        </>
      )}
      {mode === 'weekly' && (
        <div className="w-28 shrink-0">
          <GlassSelect
            value={String(value.weekday ?? 1)}
            onChange={(v) => onChange({ ...value, weekday: Number(v) })}
            options={WEEKDAY_OPTIONS}
            ariaLabel="星期"
          />
        </div>
      )}
      {(mode === 'daily' || mode === 'weekly') && (
        <input
          type="time"
          value={at}
          onChange={(e) => onChange({ ...value, at: e.target.value })}
          className="mrd-input w-32"
          aria-label="时间"
        />
      )}
    </div>
  )
}

function PluginActionPanel({
  action,
  instance,
  onError,
  beforeRun,
}: {
  action: SduiAction
  instance: PluginInstanceRecord
  onError: (msg: string | null) => void
  beforeRun: () => Promise<void>
}) {
  const [message, setMessage] = useState<string | null>(null)
  const queryClient = useQueryClient()

  const runMutation = useMutation({
    mutationFn: async () => {
      await beforeRun()
      if (action.id === 'share_patrol') {
        await validateShares()
        return '巡检已加入任务记录'
      }
      return (await runPluginAction(instance.id, action.id)).message
    },
    onMutate: () => {
      onError(null)
      setMessage(null)
    },
    onSuccess: (result) => {
      setMessage(result)
      void queryClient.invalidateQueries({ queryKey: activeThemeKey })
      void queryClient.invalidateQueries({ queryKey: activeBadgesKey })
      void queryClient.invalidateQueries({ queryKey: pluginPointsKey(instance.id) })
    },
    onError: (err) => onError(errorText(err, `${action.label}失败`)),
  })

  return (
    <div className="flex flex-wrap items-center gap-3">
      <Button
        variant="primary"
        disabled={!instance.enabled || runMutation.isPending}
        title={instance.enabled ? undefined : '启用后可用'}
        onClick={() => runMutation.mutate()}
      >
        <PlayIcon size={12} />
        <span>{runMutation.isPending ? '执行中…' : action.label}</span>
      </Button>
      {message && /^https?:\/\/\S+$/.test(message) ? (
        <a
          href={message}
          target="_blank"
          rel="noreferrer"
          className="text-xs font-semibold underline-offset-2 hover:underline"
          style={{ color: 'var(--mrd-accent)' }}
        >
          前往 {new URL(message).hostname} ↗
        </a>
      ) : message ? (
        <span className="text-xs font-medium" style={{ color: 'var(--mrd-success)' }}>
          {message}
        </span>
      ) : null}
    </div>
  )
}


function DanmakuClientCard() {
  const [show, setShow] = useState(false)
  const [notice, setNotice] = useState('')
  const queryClient = useQueryClient()
  const key = ['plugins', 'danmaku-endpoint'] as const
  const endpoint = useQuery({ queryKey: key, queryFn: fetchDanmakuClientEndpoint, enabled: show, retry: false })
  const rotate = useMutation({
    mutationFn: rotateDanmakuClientToken,
    onSuccess: (value) => { queryClient.setQueryData(key, value); setNotice('已更换，旧地址不再有效。') },
    onError: (error) => setNotice(errorText(error, '更换失败')),
  })
  const url = endpoint.data ? `${window.location.origin}${endpoint.data.path_prefix}` : ''
  return (
    <section className="space-y-2 rounded-2xl border border-[var(--mrd-border-subtle)] p-3 text-xs">
      <h3 className="text-sm font-semibold">外部客户端弹幕接入</h3>
      <p className="text-[var(--mrd-text-secondary)]">将专用地址填入支持弹弹play API 的客户端。兼容 emby-plugin-danmu 的客户端也可凭 Emby 登录按条目读取 XML。</p>
      <Button variant="ghost" size="sm" onClick={() => { setShow(!show); setNotice('') }}>{show ? '隐藏接入地址' : '显示接入地址'}</Button>
      {show && (endpoint.isLoading ? <p>正在读取地址…</p> : endpoint.isError ? <p>{errorText(endpoint.error, '读取失败')}</p> : url && (
        <>
          <input className="mrd-input mrd-input-sm" aria-label="弹幕接入地址" value={url} readOnly onFocus={(event) => event.target.select()} />
          <p className="text-[var(--mrd-text-secondary)]">地址包含访问密钥，请勿公开。</p>
          <div className="flex flex-wrap gap-2">
            <Button variant="ghost" size="sm" onClick={async () => {
              setNotice((await copyToClipboard(url)) ? '已复制' : '无法自动复制，请选中地址手动复制。')
            }}>复制地址</Button>
            <Button variant="ghost" size="sm" disabled={rotate.isPending} onClick={() => {
              if (window.confirm('更换后，所有使用旧地址的客户端都要重新配置。继续吗？')) rotate.mutate()
            }}>更换密钥</Button>
          </div>
        </>
      ))}
      <p role="status">{notice}</p>
    </section>
  )
}
