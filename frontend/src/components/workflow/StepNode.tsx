import { Handle, Position, type NodeProps } from '@xyflow/react'
import { HoverTip } from './HoverTip'
import { CATEGORY_META, branchLabel, configSummary, type StepFlowNode, type StepStatus } from './graph'

const STATUS_COLOR: Record<StepStatus, string> = {
  succeeded: 'var(--mrd-success)',
  failed: 'var(--mrd-danger)',
  cancelled: 'var(--mrd-warning)',
  running: 'var(--mrd-accent)',
  skipped: 'var(--mrd-border-strong)',
}

const HANDLE_STYLE = {
  width: 10,
  height: 10,
  border: '2px solid var(--mrd-bg-surface)',
  backgroundColor: 'var(--mrd-border-strong)',
}

export function StepNode({ data, selected }: NodeProps<StepFlowNode>) {
  const desc = data.descriptor
  const meta = CATEGORY_META[desc?.category ?? 'plugin']
  const hasInput = (desc?.inputs.length ?? 1) > 0
  const branches = desc?.branches ?? []
  const sub = configSummary(data.nodeType, data.config)
  const borderColor = data.issue
    ? 'var(--mrd-danger)'
    : data.status
      ? STATUS_COLOR[data.status]
      : selected
        ? 'var(--mrd-accent)'
        : 'var(--mrd-border-subtle)'

  return (
    <HoverTip
      content={
        <div className="space-y-1">
          <p className="font-semibold" style={{ color: 'var(--mrd-text-primary)' }}>
            {desc?.display_name ?? data.nodeType}
          </p>
          <p>{desc?.description ?? '这个步骤已不可用。'}</p>
          {data.issue && <p style={{ color: 'var(--mrd-danger)' }}>{data.issue}</p>}
          {data.runNote && <p style={{ color: 'var(--mrd-text-primary)' }}>{data.runNote}</p>}
        </div>
      }
    >
      <div
        className="relative w-44 rounded-2xl border-[1.5px] px-3 py-2.5 transition-[opacity,border-color]"
        style={{
          backgroundColor: 'var(--mrd-bg-surface)',
          borderColor,
          boxShadow: selected ? '0 0 0 3px var(--mrd-accent-soft)' : 'var(--mrd-shadow-card)',
          opacity: data.status === 'skipped' ? 0.5 : 1,
        }}
      >
        {hasInput && <Handle type="target" position={Position.Left} id="in" style={HANDLE_STYLE} />}
        <div className="flex items-center gap-2">
          <span className="h-2 w-2 shrink-0 rounded-full" style={{ backgroundColor: meta.color }} />
          <span className="truncate text-xs font-semibold">{data.label}</span>
          {data.status === 'running' && (
            <span
              className="ml-auto h-2 w-2 shrink-0 animate-pulse rounded-full"
              style={{ backgroundColor: 'var(--mrd-accent)' }}
            />
          )}
        </div>
        {data.status === 'running' && data.runNote && (
          <p className="mt-0.5 truncate pl-4 text-[10px]" style={{ color: 'var(--mrd-accent)' }} title={data.runNote}>{data.runNote}</p>
        )}
        {sub && data.status !== 'running' && (
          <p className="mt-0.5 truncate pl-4 text-[11px]" style={{ color: 'var(--mrd-text-tertiary)' }}>
            {sub}
          </p>
        )}
        {branches.length > 0 ? (
          branches.map((b, i) => {
            const top = `${((i + 1) * 100) / (branches.length + 1)}%`
            return (
              <div key={b.id}>
                <span
                  className="absolute right-2.5 -translate-y-1/2 text-[10px] font-medium"
                  style={{ top, color: 'var(--mrd-text-tertiary)' }}
                >
                  {branchLabel(b.id)}
                </span>
                <Handle type="source" position={Position.Right} id={b.id} style={{ ...HANDLE_STYLE, top }} />
              </div>
            )
          })
        ) : (
          <Handle type="source" position={Position.Right} id="out" style={HANDLE_STYLE} />
        )}
      </div>
    </HoverTip>
  )
}
