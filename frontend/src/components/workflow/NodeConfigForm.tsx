import { useQuery } from '@tanstack/react-query'
import { GlassSelect } from '../GlassSelect'
import { Switch } from '../Switch'
import { fetchPlugins, type LibraryRecord, type SduiField } from '../../lib/api'
import { WEEKDAY_OPTIONS, fieldVisible } from './graph'

function FieldRow({ label, children }: { label: string; children: React.ReactNode }) {
  return (
    <label className="block space-y-1.5">
      <span className="text-[11px] font-medium" style={{ color: 'var(--mrd-text-tertiary)' }}>
        {label}
      </span>
      {children}
    </label>
  )
}

function PluginSelect({
  label,
  capability,
  value,
  onChange,
}: {
  label: string
  capability: 'notifier' | 'task'
  value: string
  onChange: (v: string) => void
}) {
  const pluginsQuery = useQuery({ queryKey: ['plugins'], queryFn: fetchPlugins })
  const instances = (pluginsQuery.data?.instances ?? []).filter(
    (i) => i.enabled && i.capabilities.includes(capability),
  )
  const options = instances.map((i) => ({ value: i.id, label: i.display_name }))
  return (
    <GlassSelect
      size="sm"
      ariaLabel={label}
      value={value}
      options={
        capability === 'notifier'
          ? [{ value: 'all', label: '全部通知渠道' }, ...options]
          : [{ value: '', label: options.length ? '选择插件' : '没有开启的任务插件' }, ...options]
      }
      onChange={onChange}
    />
  )
}

/** Form rendered from a node's `config_sdui_schema.fields`. */
export function NodeConfigForm({
  fields,
  config,
  libraries,
  onChange,
}: {
  fields: SduiField[]
  config: Record<string, unknown>
  libraries: LibraryRecord[]
  onChange: (next: Record<string, unknown>) => void
}) {
  const set = (key: string, value: unknown) => onChange({ ...config, [key]: value })
  return (
    <div className="space-y-3">
      {fields
        .filter((f) => fieldVisible(f, config))
        .map((f) => {
          const raw = config[f.key] ?? f.default
          switch (f.kind) {
            case 'toggle':
              return (
                <div key={f.key} className="flex items-center justify-between gap-3 text-xs">
                  <span>{f.label}</span><Switch label={f.label} checked={raw === true} onChange={(v) => set(f.key, v)} />
                </div>
              )
            case 'select':
              return (
                <FieldRow key={f.key} label={f.label}>
                  <GlassSelect
                    size="sm"
                    ariaLabel={f.label}
                    value={String(raw ?? '')}
                    options={f.options ?? []}
                    onChange={(v) => set(f.key, v)}
                  />
                </FieldRow>
              )
            case 'weekday':
              return (
                <FieldRow key={f.key} label={f.label}>
                  <GlassSelect
                    size="sm"
                    ariaLabel={f.label}
                    value={String(raw ?? 1)}
                    options={WEEKDAY_OPTIONS}
                    onChange={(v) => set(f.key, Number(v))}
                  />
                </FieldRow>
              )
            case 'library':
              return (
                <FieldRow key={f.key} label={f.label}>
                  <GlassSelect
                    size="sm"
                    ariaLabel={f.label}
                    value={String(raw ?? 'all')}
                    options={[
                      { value: 'all', label: '全部媒体库' },
                      ...libraries.map((l) => ({ value: l.id, label: l.name })),
                    ]}
                    onChange={(v) => set(f.key, v)}
                  />
                </FieldRow>
              )
            case 'notifier':
              return (
                <FieldRow key={f.key} label={f.label}>
                  <PluginSelect
                    label={f.label}
                    capability="notifier"
                    value={String(raw ?? 'all')}
                    onChange={(v) => set(f.key, v)}
                  />
                </FieldRow>
              )
            case 'task_plugin':
              return (
                <FieldRow key={f.key} label={f.label}>
                  <PluginSelect
                    label={f.label}
                    capability="task"
                    value={String(raw ?? '')}
                    onChange={(v) => set(f.key, v)}
                  />
                </FieldRow>
              )
            case 'time':
              return (
                <FieldRow key={f.key} label={f.label}>
                  <input
                    type="time"
                    value={String(raw ?? '')}
                    onChange={(e) => set(f.key, e.target.value)}
                    className="mrd-input mrd-input-sm"
                  />
                </FieldRow>
              )
            case 'number':
              return (
                <FieldRow key={f.key} label={f.label}>
                  <div className="flex items-center gap-2">
                    <input
                      type="number"
                      min={f.min}
                      max={f.max}
                      step={f.step}
                      value={Number(raw ?? 0)}
                      onChange={(e) => set(f.key, Number(e.target.value))}
                      className="mrd-input mrd-input-sm"
                    />
                    {f.unit && (
                      <span className="shrink-0 text-xs" style={{ color: 'var(--mrd-text-tertiary)' }}>
                        {f.unit}
                      </span>
                    )}
                  </div>
                </FieldRow>
              )
            default:
              return null
          }
        })}
    </div>
  )
}
