import { useState, type ReactNode } from 'react'
import { Button } from './Button'
import { ArrowUpIcon, ChevronDownIcon, FolderIcon, PlusIcon, TrashIcon, XIcon } from './Icons'
import { Switch } from './Switch'

type JsonObj = Record<string, unknown>

function isPlainObject(val: unknown): val is JsonObj {
  return Boolean(val) && typeof val === 'object' && !Array.isArray(val)
}

function deepEqual(a: unknown, b: unknown): boolean {
  if (Object.is(a, b)) return true
  if (Array.isArray(a) && Array.isArray(b)) {
    return a.length === b.length && a.every((item, idx) => deepEqual(item, b[idx]))
  }
  if (isPlainObject(a) && isPlainObject(b)) {
    const keysA = Object.keys(a)
    const keysB = Object.keys(b)
    if (keysA.length !== keysB.length) return false
    return keysA.every((k) => Object.prototype.hasOwnProperty.call(b, k) && deepEqual(a[k], b[k]))
  }
  return false
}

/**
 * Computes a minimal RFC 7396 merge diff internally so users interact only with friendly UI controls.
 */
export function computeMergePatch(base: JsonObj, effective: JsonObj): JsonObj {
  const patch: JsonObj = {}

  for (const key of Object.keys(base)) {
    if (!Object.prototype.hasOwnProperty.call(effective, key)) {
      patch[key] = null
    }
  }

  for (const [key, effVal] of Object.entries(effective)) {
    if (!Object.prototype.hasOwnProperty.call(base, key)) {
      if (effVal !== null && effVal !== undefined) {
        patch[key] = effVal
      }
      continue
    }
    const baseVal = base[key]
    if (deepEqual(baseVal, effVal)) {
      continue
    }
    if (isPlainObject(baseVal) && isPlainObject(effVal)) {
      const nested = computeMergePatch(baseVal, effVal)
      if (Object.keys(nested).length > 0) {
        patch[key] = nested
      }
    } else {
      patch[key] = effVal
    }
  }

  return patch
}

export function cloneConfigObj(obj: JsonObj): JsonObj {
  return JSON.parse(JSON.stringify(obj)) as JsonObj
}

// ---------------------------------------------------------------------------
// Shared clean UI primitives
// ---------------------------------------------------------------------------

function SectionTitle({ title, subtitle }: { title: string; subtitle?: string }) {
  return (
    <div>
      <h3 className="text-xs font-semibold">{title}</h3>
      {subtitle ? (
        <p className="mt-0.5 text-[11px]" style={{ color: 'var(--mrd-text-tertiary)' }}>
          {subtitle}
        </p>
      ) : null}
    </div>
  )
}

function AppleSwitch({
  checked,
  onChange,
  label,
  hint,
}: {
  checked: boolean
  onChange: (next: boolean) => void
  label: string
  hint?: string
}) {
  return (
    <label
      className="flex cursor-pointer items-center justify-between gap-3 rounded-2xl border px-4 py-3 transition-colors"
      style={{
        backgroundColor: 'var(--mrd-bg-subtle)',
        borderColor: checked ? 'var(--mrd-accent)' : 'var(--mrd-border-subtle)',
      }}
    >
      <div>
        <p className="text-xs font-semibold">{label}</p>
        {hint ? (
          <p className="mt-0.5 text-[11px]" style={{ color: 'var(--mrd-text-tertiary)' }}>
            {hint}
          </p>
        ) : null}
      </div>
      <Switch checked={checked} onChange={onChange} label={label} />
    </label>
  )
}

function WeightSliderRow({
  label,
  hint,
  value,
  max,
  step = 5,
  onChange,
}: {
  label: string
  hint?: string
  value: number
  max: number
  step?: number
  onChange: (next: number) => void
}) {
  return (
    <div className="space-y-1.5">
      <div className="flex items-center justify-between gap-2 text-xs">
        <div>
          <span className="font-medium">{label}</span>
          {hint ? (
            <span className="ml-1.5 text-[11px]" style={{ color: 'var(--mrd-text-tertiary)' }}>
              {hint}
            </span>
          ) : null}
        </div>
        <div className="flex items-center gap-1">
          <input
            type="number"
            min={0}
            max={max * 2}
            step={step}
            value={value}
            onChange={(e) => {
              const parsed = Number.parseInt(e.target.value, 10)
              onChange(Number.isFinite(parsed) ? Math.max(0, parsed) : 0)
            }}
            className="w-16 rounded-lg border px-2 py-1 text-right font-mono text-xs outline-none"
            style={{
              backgroundColor: 'var(--mrd-bg-surface)',
              borderColor: 'var(--mrd-border-subtle)',
            }}
          />
          <span className="text-[11px]" style={{ color: 'var(--mrd-text-tertiary)' }}>
            分
          </span>
        </div>
      </div>
      <input
        type="range"
        min={0}
        max={max}
        step={step}
        value={Math.min(max, Math.max(0, value))}
        onChange={(e) => onChange(Number.parseInt(e.target.value, 10) || 0)}
        className="h-1.5 w-full cursor-pointer accent-[var(--mrd-accent)]"
      />
    </div>
  )
}

function NumberField({
  label,
  unit,
  hint,
  value,
  min,
  max,
  step = 1,
  onChange,
}: {
  label: string
  unit?: string
  hint?: string
  value: number
  min?: number
  max?: number
  step?: number
  onChange: (next: number) => void
}) {
  return (
    <div
      className="rounded-2xl border p-3.5"
      style={{
        backgroundColor: 'var(--mrd-bg-subtle)',
        borderColor: 'var(--mrd-border-subtle)',
      }}
    >
      <div className="flex items-baseline justify-between gap-2">
        <label className="text-xs font-medium">{label}</label>
        {unit ? (
          <span className="text-[11px]" style={{ color: 'var(--mrd-text-tertiary)' }}>
            {unit}
          </span>
        ) : null}
      </div>
      <input
        type="number"
        min={min}
        max={max}
        step={step}
        value={Number.isFinite(value) ? value : 0}
        onChange={(e) => {
          const parsed = step < 1 ? Number.parseFloat(e.target.value) : Number.parseInt(e.target.value, 10)
          if (Number.isFinite(parsed)) {
            onChange(min !== undefined ? Math.max(min, parsed) : parsed)
          }
        }}
        className="mrd-input mt-2 font-mono text-xs"
      />
      {hint ? (
        <p className="mt-1.5 text-[11px]" style={{ color: 'var(--mrd-text-tertiary)' }}>
          {hint}
        </p>
      ) : null}
    </div>
  )
}

// ---------------------------------------------------------------------------
// 1. Naming Visual Editor
// ---------------------------------------------------------------------------

const NAMING_FIELDS: { key: string; label: string; hint: string }[] = [
  { key: 'movie_dir', label: '电影文件夹命名格式', hint: '整理电影时创建的独立作品文件夹名' },
  { key: 'movie_file', label: '电影文件命名格式', hint: '不含扩展名的电影主文件名' },
  { key: 'series_dir', label: '剧集主文件夹格式', hint: '整部剧集或动画的主目录名' },
  { key: 'season_dir', label: '分季子目录格式', hint: '各季剧集所在的子目录（如 Season 01）' },
  { key: 'episode_file', label: '单集文件名格式', hint: '每一集视频的文件名格式（含季集编号）' },
]

const NAMING_TOKENS: { label: string; token: string }[] = [
  { label: '片名', token: '{{ title }}' },
  { label: '年份', token: '{{ year }}' },
  { label: 'TMDb 编号', token: '{{ tmdb_id }}' },
  { label: '分辨率', token: '{{ resolution }}' },
  { label: '动态范围', token: '{{ dynamic_range }}' },
  { label: '视频编码', token: '{{ video_codec }}' },
  { label: '音轨格式', token: '{{ audio_codec }}' },
  { label: '字幕标签', token: '{{ subtitle_tag }}' },
  { label: '发布组', token: '{{ release_group }}' },
  { label: '两位季号', token: '{{ season_pad }}' },
  { label: '两位集号', token: '{{ episode_pad }}' },
  { label: '单集标题', token: '{{ episode_title }}' },
]

const SAMPLE_MOVIE_VARS: Record<string, string> = {
  title: '沙丘',
  year: '2021',
  tmdb_id: '438631',
  resolution: '2160p',
  dynamic_range: 'DV',
  video_codec: 'HEVC',
  audio_codec: 'TrueHD',
  subtitle_tag: '特效中字',
  edition: 'IMAX',
  release_group: 'CHD',
  season_pad: '01',
  episode_pad: '01',
  episode_title: '',
}

const SAMPLE_SERIES_VARS: Record<string, string> = {
  title: '三体',
  year: '2024',
  tmdb_id: '108545',
  resolution: '2160p',
  dynamic_range: 'HDR10',
  video_codec: 'HEVC',
  audio_codec: 'DDP',
  subtitle_tag: '简繁中字',
  edition: '',
  release_group: 'ADWeb',
  season_pad: '01',
  episode_pad: '01',
  episode_title: '科学边界',
}

function renderTemplatePreview(tpl: string, vars: Record<string, string>): string {
  if (!tpl.trim()) return '未填写模板'
  let out = tpl
  out = out.replace(
    /\{%\s*if\s+([a-zA-Z0-9_]+)\s*%\}([\s\S]*?)\{%\s*endif\s*%\}/g,
    (_, key: string, inner: string) => (vars[key] ? inner : ''),
  )
  out = out.replace(
    /\{\{\s*\[([^\]]+)\]\s*\|\s*compact_join\(['"]([^'"]*)['"]\)\s*\}\}/g,
    (_, listRaw: string, sep: string) => {
      const vals = listRaw
        .split(',')
        .map((s) => vars[s.trim()] ?? '')
        .filter((v) => v.length > 0)
      return vals.join(sep)
    },
  )
  out = out.replace(/\{\{\s*([a-zA-Z0-9_]+)\s*\}\}/g, (_, key: string) => vars[key] ?? '')
  return out.replace(/\s{2,}/g, ' ').replace(/\s*\.\s*(?=\.|$)/g, '').trim()
}

export function NamingVisualEditor({
  config,
  onChange,
}: {
  config: JsonObj
  onChange: (next: JsonObj) => void
}) {
  const [focusedField, setFocusedField] = useState<string>('movie_file')

  function readStr(key: string): string {
    const val = config[key]
    return typeof val === 'string' ? val : ''
  }

  function updateField(key: string, val: string) {
    onChange({ ...config, [key]: val })
  }

  function insertToken(token: string) {
    const cur = readStr(focusedField)
    const next = cur ? `${cur} ${token}` : token
    updateField(focusedField, next)
  }

  const moviePreview = `${renderTemplatePreview(readStr('movie_dir'), SAMPLE_MOVIE_VARS)} / ${renderTemplatePreview(readStr('movie_file'), SAMPLE_MOVIE_VARS)}.mkv`
  const tvPreview = `${renderTemplatePreview(readStr('series_dir'), SAMPLE_SERIES_VARS)} / ${renderTemplatePreview(readStr('season_dir'), SAMPLE_SERIES_VARS)} / ${renderTemplatePreview(readStr('episode_file'), SAMPLE_SERIES_VARS)}.mkv`

  return (
    <div className="space-y-5">
      <div
        className="rounded-2xl border p-4"
        style={{
          backgroundColor: 'var(--mrd-bg-subtle)',
          borderColor: 'var(--mrd-border-subtle)',
        }}
      >
        <SectionTitle
          title="实时整理效果预览"
          subtitle="修改下方任意一栏，上方立即演示整理进目录后的真实路径效果"
        />
        <div className="mt-3 space-y-2 text-xs">
          <div
            className="flex flex-wrap items-baseline gap-2 rounded-xl px-3 py-2"
            style={{ backgroundColor: 'var(--mrd-bg-surface)' }}
          >
            <span
              className="shrink-0 rounded-md px-2 py-0.5 text-[10px] font-semibold"
              style={{ backgroundColor: 'var(--mrd-accent-soft)', color: 'var(--mrd-accent)' }}
            >
              电影示例
            </span>
            <span className="break-all font-mono text-[11px]">{moviePreview}</span>
          </div>
          <div
            className="flex flex-wrap items-baseline gap-2 rounded-xl px-3 py-2"
            style={{ backgroundColor: 'var(--mrd-bg-surface)' }}
          >
            <span
              className="shrink-0 rounded-md px-2 py-0.5 text-[10px] font-semibold"
              style={{ backgroundColor: 'var(--mrd-success-soft)', color: 'var(--mrd-success)' }}
            >
              剧集示例
            </span>
            <span className="break-all font-mono text-[11px]">{tvPreview}</span>
          </div>
        </div>
      </div>

      <div className="grid gap-3.5 md:grid-cols-2">
        {NAMING_FIELDS.map((field, idx) => {
          const val = readStr(field.key)
          const empty = !val.trim()
          const isWide = idx === 4
          return (
            <div
              key={field.key}
              className={`rounded-2xl border p-3.5 transition-colors ${isWide ? 'md:col-span-2' : ''}`}
              style={{
                backgroundColor: 'var(--mrd-bg-subtle)',
                borderColor: empty
                  ? 'var(--mrd-danger)'
                  : focusedField === field.key
                    ? 'var(--mrd-accent)'
                    : 'var(--mrd-border-subtle)',
              }}
            >
              <div className="flex items-center justify-between gap-2">
                <label className="text-xs font-semibold">{field.label}</label>
                {focusedField === field.key ? (
                  <span className="text-[10px] font-medium" style={{ color: 'var(--mrd-accent)' }}>
                    点击下方变量可直接插入此框
                  </span>
                ) : null}
              </div>
              <input
                type="text"
                value={val}
                onFocus={() => setFocusedField(field.key)}
                onChange={(e) => updateField(field.key, e.target.value)}
                spellCheck={false}
                className="mrd-input mt-2 font-mono text-xs"
              />
              <p className="mt-1.5 text-[11px]" style={{ color: empty ? 'var(--mrd-danger)' : 'var(--mrd-text-tertiary)' }}>
                {empty ? '此字段不能为空' : field.hint}
              </p>
            </div>
          )
        })}
      </div>

      <div>
        <p className="mb-2 text-[11px] font-medium" style={{ color: 'var(--mrd-text-secondary)' }}>
          快捷插入常用字段变量（先点击上方要改的输入框，再点按钮即可追加）
        </p>
        <div className="flex flex-wrap gap-1.5">
          {NAMING_TOKENS.map((item) => (
            <Button size="sm" key={item.token} onClick={() => insertToken(item.token)}>
              + {item.label}
            </Button>
          ))}
        </div>
      </div>
    </div>
  )
}

// ---------------------------------------------------------------------------
// 2. Classify Visual Editor
// ---------------------------------------------------------------------------

interface ClassifyRuleItem {
  id: string
  target_dir: string
  when: {
    media_kind?: string[]
    origin_countries_any?: string[]
    genre_ids_any?: number[]
  }
}

const MEDIA_KIND_CHIPS: { id: string; label: string }[] = [
  { id: 'movie', label: '电影' },
  { id: 'tv', label: '剧集' },
  { id: 'anime', label: '动画' },
]

const COUNTRY_CHIPS: { code: string; label: string }[] = [
  { code: 'CN', label: '中国大陆' },
  { code: 'HK', label: '中国香港' },
  { code: 'TW', label: '中国台湾' },
  { code: 'JP', label: '日本' },
  { code: 'KR', label: '韩国' },
  { code: 'US', label: '美国' },
  { code: 'GB', label: '英国' },
]

const GENRE_CHIPS: { id: number; label: string }[] = [
  { id: 16, label: '动画' },
  { id: 99, label: '纪录片' },
  { id: 10762, label: '少儿' },
  { id: 10764, label: '真人秀' },
  { id: 10767, label: '脱口秀' },
  { id: 18, label: '剧情' },
  { id: 35, label: '喜剧' },
  { id: 28, label: '动作' },
  { id: 878, label: '科幻' },
  { id: 9648, label: '悬疑' },
  { id: 80, label: '犯罪' },
  { id: 10751, label: '家庭' },
]

function parseClassifyRules(raw: unknown): ClassifyRuleItem[] {
  if (!Array.isArray(raw)) return []
  return raw
    .filter(isPlainObject)
    .map((r, idx) => {
      const whenRaw = isPlainObject(r.when) ? r.when : {}
      const kinds = Array.isArray(whenRaw.media_kind)
        ? whenRaw.media_kind.filter((v): v is string => typeof v === 'string')
        : []
      const countries = Array.isArray(whenRaw.origin_countries_any)
        ? whenRaw.origin_countries_any.filter((v): v is string => typeof v === 'string')
        : []
      const genres = Array.isArray(whenRaw.genre_ids_any)
        ? whenRaw.genre_ids_any.filter((v): v is number => typeof v === 'number')
        : []
      const when: ClassifyRuleItem['when'] = {}
      if (kinds.length > 0) when.media_kind = kinds
      if (countries.length > 0) when.origin_countries_any = countries
      if (genres.length > 0) when.genre_ids_any = genres
      return {
        id: typeof r.id === 'string' && r.id.trim() ? r.id : `rule_${idx + 1}`,
        target_dir: typeof r.target_dir === 'string' ? r.target_dir : '',
        when,
      }
    })
}

export function ClassifyVisualEditor({
  config,
  onChange,
}: {
  config: JsonObj
  onChange: (next: JsonObj) => void
}) {
  const rules = parseClassifyRules(config.rules)
  const fallback = typeof config.fallback === 'string' ? config.fallback : ''

  function commitRules(nextRules: ClassifyRuleItem[]) {
    onChange({
      ...config,
      rules: nextRules.map((r) => {
        const cleanWhen: JsonObj = {}
        if (r.when.media_kind && r.when.media_kind.length > 0) {
          cleanWhen.media_kind = r.when.media_kind
        }
        if (r.when.origin_countries_any && r.when.origin_countries_any.length > 0) {
          cleanWhen.origin_countries_any = r.when.origin_countries_any
        }
        if (r.when.genre_ids_any && r.when.genre_ids_any.length > 0) {
          cleanWhen.genre_ids_any = r.when.genre_ids_any
        }
        return {
          id: r.id,
          target_dir: r.target_dir,
          when: cleanWhen,
        }
      }),
    })
  }

  function toggleItem<T>(list: T[] | undefined, value: T): T[] {
    const arr = list ?? []
    return arr.includes(value) ? arr.filter((x) => x !== value) : [...arr, value]
  }

  function moveRule(idx: number, delta: -1 | 1) {
    const target = idx + delta
    if (target < 0 || target >= rules.length) return
    const copy = [...rules]
    const [removed] = copy.splice(idx, 1)
    copy.splice(target, 0, removed)
    commitRules(copy)
  }

  function addRule() {
    commitRules([
      ...rules,
      {
        id: `custom_${Date.now().toString(36)}`,
        target_dir: '电影/自定义收藏',
        when: { media_kind: ['movie'] },
      },
    ])
  }

  return (
    <div className="space-y-4">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <SectionTitle
          title="分库归档规则顺序"
          subtitle="整理时按卡片从上到下依次判断，最先满足全部已勾选条件的规则会决定存放目录"
        />
        <Button variant="tonal" onClick={addRule}>
          <PlusIcon size={13} />
          <span>新增分类规则</span>
        </Button>
      </div>

      <div className="space-y-3">
        {rules.map((rule, idx) => {
          const extraCountries = (rule.when.origin_countries_any ?? []).filter(
            (c) => !COUNTRY_CHIPS.some((chip) => chip.code === c),
          )
          return (
            <div
              key={`${rule.id}-${idx}`}
              className="rounded-2xl border p-4"
              style={{
                backgroundColor: 'var(--mrd-bg-subtle)',
                borderColor: !rule.target_dir.trim() ? 'var(--mrd-danger)' : 'var(--mrd-border-subtle)',
              }}
            >
              <div className="flex flex-wrap items-center justify-between gap-3">
                <div className="flex min-w-0 flex-1 items-center gap-2.5">
                  <span
                    className="shrink-0 rounded-lg px-2 py-0.5 text-[11px] font-semibold"
                    style={{ backgroundColor: 'var(--mrd-accent-soft)', color: 'var(--mrd-accent)' }}
                  >
                    第 {idx + 1} 顺位
                  </span>
                  <div className="flex min-w-0 flex-1 items-center gap-1.5">
                    <FolderIcon size={14} style={{ color: 'var(--mrd-text-tertiary)' }} />
                    <input
                      type="text"
                      value={rule.target_dir}
                      onChange={(e) => {
                        const copy = [...rules]
                        copy[idx] = { ...rule, target_dir: e.target.value }
                        commitRules(copy)
                      }}
                      placeholder="例如：电影/华语电影"
                      className="mrd-input py-1.5 text-xs font-medium"
                    />
                  </div>
                </div>

                <div className="flex items-center gap-1">
                  <Button
                    size="icon-sm"
                    disabled={idx === 0}
                    onClick={() => moveRule(idx, -1)}
                    title="提高优先顺位"
                    style={{ backgroundColor: 'var(--mrd-bg-surface)' }}
                  >
                    <ArrowUpIcon size={13} />
                  </Button>
                  <Button
                    size="icon-sm"
                    disabled={idx === rules.length - 1}
                    onClick={() => moveRule(idx, 1)}
                    title="降低优先顺位"
                    style={{ backgroundColor: 'var(--mrd-bg-surface)' }}
                  >
                    <ChevronDownIcon size={13} />
                  </Button>
                  <Button
                    variant="danger-soft"
                    size="icon-sm"
                    disabled={rules.length <= 1}
                    onClick={() => commitRules(rules.filter((_, i) => i !== idx))}
                    title="删除此规则"
                  >
                    <TrashIcon size={13} />
                  </Button>
                </div>
              </div>

              <div className="mt-3.5 grid gap-3 sm:grid-cols-3">
                <div>
                  <p className="mb-1.5 text-[11px] font-medium" style={{ color: 'var(--mrd-text-secondary)' }}>
                    媒体体裁（不选表示不限）
                  </p>
                  <div className="flex flex-wrap gap-1.5">
                    {MEDIA_KIND_CHIPS.map((chip) => {
                      const active = (rule.when.media_kind ?? []).includes(chip.id)
                      return (
                        <button
                          key={chip.id}
                          type="button"
                          onClick={() => {
                            const copy = [...rules]
                            copy[idx] = {
                              ...rule,
                              when: {
                                ...rule.when,
                                media_kind: toggleItem(rule.when.media_kind, chip.id),
                              },
                            }
                            commitRules(copy)
                          }}
                          className="cursor-pointer rounded-lg px-2.5 py-1 text-[11px] font-medium transition-colors"
                          style={{
                            backgroundColor: active ? 'var(--mrd-accent)' : 'var(--mrd-bg-surface)',
                            color: active ? '#fff' : 'var(--mrd-text-secondary)',
                          }}
                        >
                          {chip.label}
                        </button>
                      )
                    })}
                  </div>
                </div>

                <div>
                  <p className="mb-1.5 text-[11px] font-medium" style={{ color: 'var(--mrd-text-secondary)' }}>
                    制片地区（命中任一即符合）
                  </p>
                  <div className="flex flex-wrap gap-1.5">
                    {COUNTRY_CHIPS.map((chip) => {
                      const active = (rule.when.origin_countries_any ?? []).includes(chip.code)
                      return (
                        <button
                          key={chip.code}
                          type="button"
                          onClick={() => {
                            const copy = [...rules]
                            copy[idx] = {
                              ...rule,
                              when: {
                                ...rule.when,
                                origin_countries_any: toggleItem(rule.when.origin_countries_any, chip.code),
                              },
                            }
                            commitRules(copy)
                          }}
                          className="cursor-pointer rounded-lg px-2 py-1 text-[11px] font-medium transition-colors"
                          style={{
                            backgroundColor: active ? 'var(--mrd-accent)' : 'var(--mrd-bg-surface)',
                            color: active ? '#fff' : 'var(--mrd-text-secondary)',
                          }}
                        >
                          {chip.label}
                        </button>
                      )
                    })}
                    {extraCountries.map((code) => (
                      <Button
                        variant="primary"
                        size="sm"
                        className="font-mono"
                        key={code}
                        onClick={() => {
                          const copy = [...rules]
                          copy[idx] = {
                            ...rule,
                            when: {
                              ...rule.when,
                              origin_countries_any: toggleItem(rule.when.origin_countries_any, code),
                            },
                          }
                          commitRules(copy)
                        }}
                      >
                        {code} ×
                      </Button>
                    ))}
                  </div>
                </div>

                <div>
                  <p className="mb-1.5 text-[11px] font-medium" style={{ color: 'var(--mrd-text-secondary)' }}>
                    影视题材标签（命中任一即符合）
                  </p>
                  <div className="flex flex-wrap gap-1.5">
                    {GENRE_CHIPS.map((chip) => {
                      const active = (rule.when.genre_ids_any ?? []).includes(chip.id)
                      return (
                        <button
                          key={chip.id}
                          type="button"
                          onClick={() => {
                            const copy = [...rules]
                            copy[idx] = {
                              ...rule,
                              when: {
                                ...rule.when,
                                genre_ids_any: toggleItem(rule.when.genre_ids_any, chip.id),
                              },
                            }
                            commitRules(copy)
                          }}
                          className="cursor-pointer rounded-lg px-2 py-1 text-[11px] font-medium transition-colors"
                          style={{
                            backgroundColor: active ? 'var(--mrd-accent)' : 'var(--mrd-bg-surface)',
                            color: active ? '#fff' : 'var(--mrd-text-secondary)',
                          }}
                        >
                          {chip.label}
                        </button>
                      )
                    })}
                  </div>
                </div>
              </div>
            </div>
          )
        })}
      </div>

      <div
        className="rounded-2xl border p-4"
        style={{
          backgroundColor: 'var(--mrd-bg-subtle)',
          borderColor: !fallback.trim() ? 'var(--mrd-danger)' : 'var(--mrd-border-subtle)',
        }}
      >
        <label className="text-xs font-semibold">未命中上方任何规则时的兜底目录名</label>
        <input
          type="text"
          value={fallback}
          onChange={(e) => onChange({ ...config, fallback: e.target.value })}
          placeholder="未分类影视"
          className="mrd-input mt-2 text-xs"
        />
      </div>
    </div>
  )
}

// ---------------------------------------------------------------------------
// 3. Washing Visual Editor
// ---------------------------------------------------------------------------

const WEIGHT_GROUPS: {
  groupKey: string
  title: string
  max: number
  items: { key: string; label: string; hint?: string }[]
}[] = [
  {
    groupKey: 'resolution_weights',
    title: '清晰度分辨率偏好',
    max: 600,
    items: [
      { key: '2160p', label: '4K 超高清', hint: '2160p' },
      { key: '1080p', label: '1080p 全高清' },
      { key: '720p', label: '720p 高清' },
    ],
  },
  {
    groupKey: 'source_weights',
    title: '片源载体规格偏好',
    max: 300,
    items: [
      { key: 'remux', label: '蓝光无损封装', hint: 'Remux' },
      { key: 'bluray', label: '蓝光重编码', hint: 'BluRay' },
      { key: 'web_dl', label: '流媒体直抓', hint: 'WEB-DL' },
      { key: 'hdtv', label: '电视录制', hint: 'HDTV' },
    ],
  },
  {
    groupKey: 'dynamic_range_weights',
    title: 'HDR 动态范围偏好',
    max: 250,
    items: [
      { key: 'dv', label: '杜比视界', hint: 'Dolby Vision' },
      { key: 'hdr10_plus', label: 'HDR10+' },
      { key: 'hdr10', label: 'HDR10' },
      { key: 'sdr', label: '标准色彩', hint: 'SDR' },
    ],
  },
  {
    groupKey: 'audio_weights',
    title: '音轨格式偏好',
    max: 150,
    items: [
      { key: 'truehd_atmos', label: '杜比全景声', hint: 'TrueHD Atmos' },
      { key: 'dts_hd', label: 'DTS-HD 高清音轨' },
      { key: 'ddp', label: '杜比数字+', hint: 'DDP' },
    ],
  },
  {
    groupKey: 'subtitle_weights',
    title: '中文字幕加分偏好',
    max: 200,
    items: [
      { key: 'ass_zh', label: '特效双语字幕', hint: 'ASS/SSA' },
      { key: 'zh', label: '常规中文字幕' },
      { key: 'none', label: '无内封中字标签' },
    ],
  },
]

export function WashingVisualEditor({
  config,
  onChange,
}: {
  config: JsonObj
  onChange: (next: JsonObj) => void
}) {
  const [newKeyword, setNewKeyword] = useState('')

  const minAccept = typeof config.min_accept_score === 'number' ? config.min_accept_score : 300
  const stopUpgrade = typeof config.stop_upgrade_score === 'number' ? config.stop_upgrade_score : 620
  const minDelta = typeof config.min_upgrade_delta === 'number' ? config.min_upgrade_delta : 70
  const maxEpGb = typeof config.max_episode_size_gb === 'number' ? config.max_episode_size_gb : null
  const excludePatterns = Array.isArray(config.exclude_patterns)
    ? config.exclude_patterns.filter((v): v is string => typeof v === 'string')
    : []

  function readWeight(groupKey: string, itemKey: string): number {
    const group = isPlainObject(config[groupKey]) ? (config[groupKey] as JsonObj) : {}
    const val = group[itemKey]
    return typeof val === 'number' ? val : 0
  }

  function updateWeight(groupKey: string, itemKey: string, nextVal: number) {
    const prevGroup = isPlainObject(config[groupKey]) ? (config[groupKey] as JsonObj) : {}
    onChange({
      ...config,
      [groupKey]: {
        ...prevGroup,
        [itemKey]: nextVal,
      },
    })
  }

  function addExcludeKeyword() {
    const clean = newKeyword.trim()
    if (!clean || excludePatterns.includes(clean)) {
      setNewKeyword('')
      return
    }
    onChange({
      ...config,
      exclude_patterns: [...excludePatterns, clean],
    })
    setNewKeyword('')
  }

  return (
    <div className="space-y-5">
      <div className="grid gap-3 sm:grid-cols-2 lg:grid-cols-4">
        <NumberField
          label="最低入库门槛分"
          unit="分"
          hint="低于此分数的低清资源直接跳过"
          value={minAccept}
          min={0}
          step={10}
          onChange={(v) => onChange({ ...config, min_accept_score: v })}
        />
        <NumberField
          label="满意止洗目标分"
          unit="分"
          hint="达到此分数后认为已足够满意，不再替换"
          value={stopUpgrade}
          min={0}
          step={10}
          onChange={(v) => onChange({ ...config, stop_upgrade_score: v })}
        />
        <NumberField
          label="换源升级最小分差"
          unit="分"
          hint="新版必须比旧版高出这么多分才替换，防频繁折腾"
          value={minDelta}
          min={0}
          step={5}
          onChange={(v) => onChange({ ...config, min_upgrade_delta: v })}
        />
        <div
          className="rounded-2xl border p-3.5"
          style={{
            backgroundColor: 'var(--mrd-bg-subtle)',
            borderColor: 'var(--mrd-border-subtle)',
          }}
        >
          <div className="flex items-baseline justify-between gap-2">
            <label className="text-xs font-medium">剧集单集体积上限</label>
            <span className="text-[11px]" style={{ color: 'var(--mrd-text-tertiary)' }}>
              GB
            </span>
          </div>
          <input
            type="number"
            min={1}
            step={1}
            value={maxEpGb ?? ''}
            placeholder="留空不限制"
            onChange={(e) => {
              const raw = e.target.value.trim()
              if (!raw) {
                const copy = { ...config }
                delete copy.max_episode_size_gb
                onChange(copy)
              } else {
                const parsed = Number.parseFloat(raw)
                if (Number.isFinite(parsed) && parsed > 0) {
                  onChange({ ...config, max_episode_size_gb: parsed })
                }
              }
            }}
            className="mrd-input mt-2 font-mono text-xs"
          />
          <p className="mt-1.5 text-[11px]" style={{ color: 'var(--mrd-text-tertiary)' }}>
            超过此体积的剧集单集可自动跳过
          </p>
        </div>
      </div>

      {minAccept > stopUpgrade && (
        <div
          className="rounded-xl px-3.5 py-2 text-xs font-medium"
          style={{ backgroundColor: 'var(--mrd-warning-soft)', color: 'var(--mrd-warning)' }}
        >
          注意：满意止洗目标分不能低于最低入库门槛分，否则无法正常保存。
        </div>
      )}

      <div className="grid gap-4 md:grid-cols-2">
        {WEIGHT_GROUPS.map((group, idx) => (
          <div
            key={group.groupKey}
            className={`space-y-3 rounded-2xl border p-4 ${idx === 4 ? 'md:col-span-2' : ''}`}
            style={{
              backgroundColor: 'var(--mrd-bg-subtle)',
              borderColor: 'var(--mrd-border-subtle)',
            }}
          >
            <SectionTitle title={group.title} />
            <div className={idx === 4 ? 'grid gap-4 sm:grid-cols-3' : 'space-y-3'}>
              {group.items.map((item) => (
                <WeightSliderRow
                  key={item.key}
                  label={item.label}
                  hint={item.hint}
                  max={group.max}
                  value={readWeight(group.groupKey, item.key)}
                  onChange={(v) => updateWeight(group.groupKey, item.key, v)}
                />
              ))}
            </div>
          </div>
        ))}
      </div>

      <div
        className="space-y-3 rounded-2xl border p-4"
        style={{
          backgroundColor: 'var(--mrd-bg-subtle)',
          borderColor: 'var(--mrd-border-subtle)',
        }}
      >
        <SectionTitle
          title="自动屏蔽排除词"
          subtitle="文件名只要出现以下任意关键词（不区分大小写），立即跳过不整理入库"
        />
        <div className="flex flex-wrap gap-2">
          {excludePatterns.map((word) => (
            <span
              key={word}
              className="inline-flex items-center gap-1.5 rounded-full border px-3 py-1 text-xs font-medium"
              style={{
                backgroundColor: 'var(--mrd-bg-surface)',
                borderColor: 'var(--mrd-border-subtle)',
              }}
            >
              <span>{word}</span>
              <button
                type="button"
                onClick={() =>
                  onChange({
                    ...config,
                    exclude_patterns: excludePatterns.filter((x) => x !== word),
                  })
                }
                aria-label={`移除 ${word}`}
                className="cursor-pointer opacity-60 hover:opacity-100"
              >
                <XIcon size={12} />
              </button>
            </span>
          ))}
        </div>
        <div className="flex max-w-md gap-2">
          <input
            type="text"
            value={newKeyword}
            onChange={(e) => setNewKeyword(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === 'Enter') {
                e.preventDefault()
                addExcludeKeyword()
              }
            }}
            placeholder="输入想自动跳过的词（如 CAM、预告）后回车"
            className="mrd-input py-1.5 text-xs"
          />
          <Button variant="tonal" onClick={addExcludeKeyword}>
            添加
          </Button>
        </div>
      </div>
    </div>
  )
}

// ---------------------------------------------------------------------------
// 4. 115 Guard Visual Editor
// ---------------------------------------------------------------------------

export function P115GuardVisualEditor({
  config,
  onChange,
}: {
  config: JsonObj
  onChange: (next: JsonObj) => void
}) {
  function num(key: string, fallback: number): number {
    const val = config[key]
    return typeof val === 'number' ? val : fallback
  }

  const trip911 = Boolean(config.trip_on_911 ?? true)
  const cooldownSec = num('open_cooldown_sec', 1800)
  const cacheTtlSec = num('url_cache_ttl_sec', 900)

  return (
    <div className="space-y-5">
      <EditorGroupCard title="请求速率与增量同步节奏" subtitle="控制与 115 网盘交互的并发频率，数值越保守账号越安全">
        <div className="grid gap-3 sm:grid-cols-2 lg:grid-cols-3">
          <NumberField
            label="读取目录 / 取链速率"
            unit="次/秒"
            hint="日常播放与浏览目录上限，单号建议 1.5 ~ 3.0"
            value={num('read_qps', 1.5)}
            min={0.5}
            max={20}
            step={0.5}
            onChange={(v) => onChange({ ...config, read_qps: v })}
          />
          <NumberField
            label="写入整理 / 移动速率"
            unit="次/秒"
            hint="重命名、移动目录等写操作配额，建议低于读取"
            value={num('write_qps', 0.5)}
            min={0.2}
            max={10}
            step={0.1}
            onChange={(v) => onChange({ ...config, write_qps: v })}
          />
          <NumberField
            label="短时突发令牌桶"
            unit="次"
            hint="允许连续点击同时瞬发放行的请求数"
            value={num('burst_capacity', 3)}
            min={1}
            max={50}
            onChange={(v) => onChange({ ...config, burst_capacity: v })}
          />
          <NumberField
            label="生活事件增量监听间隔"
            unit="秒"
            hint="自动感应 115 云端新增文件的时间间隔"
            value={num('life_poll_interval_sec', 30)}
            min={5}
            max={600}
            step={5}
            onChange={(v) => onChange({ ...config, life_poll_interval_sec: v })}
          />
          <NumberField
            label="直链缓存有效时间"
            unit="秒"
            hint={`约 ${Math.round(cacheTtlSec / 60)} 分钟内连续播放同一影片免重复向 115 取链`}
            value={cacheTtlSec}
            min={60}
            max={7200}
            step={60}
            onChange={(v) => onChange({ ...config, url_cache_ttl_sec: v })}
          />
          <NumberField
            label="并发请求合并窗口"
            unit="毫秒"
            hint="多名用户同时打开同一部片时合并为 1 次上游取链"
            value={num('singleflight_ttl_ms', 1500)}
            min={100}
            max={10000}
            step={100}
            onChange={(v) => onChange({ ...config, singleflight_ttl_ms: v })}
          />
        </div>
      </EditorGroupCard>

      <EditorGroupCard title="风控告警自动熔断保护" subtitle="触发异常响应后立即自动暂停该账号请求并进入冷却期，避免封号">
        <div className="space-y-3">
          <AppleSwitch
            checked={trip911}
            onChange={(v) => onChange({ ...config, trip_on_911: v })}
            label="遇到 911 安全验证信号立即秒断保护"
            hint="强烈建议开启：一旦 115 要求安全校验立刻停发请求，等待冷却或手动恢复"
          />
          <div className="grid gap-3 sm:grid-cols-2 lg:grid-cols-4">
            <NumberField
              label="5 分钟内 429 限流熔断阈值"
              unit="次"
              value={num('trip_429_in_5m', 3)}
              min={1}
              max={50}
              onChange={(v) => onChange({ ...config, trip_429_in_5m: v })}
            />
            <NumberField
              label="5 分钟内 403 拒绝熔断阈值"
              unit="次"
              value={num('trip_403_in_5m', 2)}
              min={1}
              max={50}
              onChange={(v) => onChange({ ...config, trip_403_in_5m: v })}
            />
            <NumberField
              label="熔断冷却恢复时间"
              unit="秒"
              hint={`约 ${Math.round(cooldownSec / 60)} 分钟后进入半开试探恢复`}
              value={cooldownSec}
              min={60}
              max={86400}
              step={60}
              onChange={(v) => onChange({ ...config, open_cooldown_sec: v })}
            />
            <NumberField
              label="半开状态试探放行次数"
              unit="次"
              value={num('half_open_max_probes', 3)}
              min={1}
              max={20}
              onChange={(v) => onChange({ ...config, half_open_max_probes: v })}
            />
          </div>
        </div>
      </EditorGroupCard>
    </div>
  )
}

function EditorGroupCard({
  title,
  subtitle,
  children,
}: {
  title: string
  subtitle?: string
  children: ReactNode
}) {
  return (
    <div className="space-y-3">
      <SectionTitle title={title} subtitle={subtitle} />
      {children}
    </div>
  )
}
