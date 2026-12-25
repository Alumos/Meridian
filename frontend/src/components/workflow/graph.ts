import type { Edge, Node } from '@xyflow/react'
import type {
  GraphEdgeJson,
  GraphJson,
  GraphNodeJson,
  NodeCategory,
  NodeDescriptor,
  SduiField,
  WorkflowRun,
} from '../../lib/api'

export const RUN_STATUS_META: Record<WorkflowRun['status'], { label: string; color: string }> = {
  pending: { label: '等待中', color: 'var(--mrd-text-tertiary)' },
  running: { label: '运行中', color: 'var(--mrd-accent)' },
  succeeded: { label: '成功', color: 'var(--mrd-success)' },
  failed: { label: '失败', color: 'var(--mrd-danger)' },
  cancelled: { label: '已取消', color: 'var(--mrd-warning)' },
}

export type StepStatus = 'succeeded' | 'failed' | 'skipped' | 'cancelled' | 'running'

export interface StepData extends Record<string, unknown> {
  label: string
  nodeType: string
  config: Record<string, unknown>
  descriptor?: NodeDescriptor
  extra: Pick<GraphNodeJson, 'retry_policy' | 'on_error_mode' | 'enabled'>
  status?: StepStatus
  issue?: string
  runNote?: string
}

export type StepFlowNode = Node<StepData, 'step'>

export const CATEGORY_META: Record<NodeCategory, { label: string; color: string }> = {
  trigger: { label: '触发', color: '#8b5cf6' },
  storage: { label: '入库', color: '#0ea5e9' },
  media: { label: '媒体', color: '#f59e0b' },
  delivery: { label: '交付', color: '#10b981' },
  notify: { label: '检查与通知', color: '#ef4444' },
  control: { label: '控制', color: '#64748b' },
  plugin: { label: '插件', color: '#ec4899' },
}

export const CATEGORY_ORDER: NodeCategory[] = [
  'trigger',
  'storage',
  'media',
  'delivery',
  'notify',
  'control',
  'plugin',
]

const BRANCH_LABELS: Record<string, string> = { yes: '是', no: '否' }

export function branchLabel(id: string): string {
  return BRANCH_LABELS[id] ?? id
}

function toFlowEdge(e: GraphEdgeJson): Edge {
  const branch = e.condition.startsWith('branch:') ? e.condition.slice('branch:'.length) : null
  return {
    id: e.id,
    source: e.source,
    target: e.target,
    sourceHandle: branch ?? 'out',
    targetHandle: 'in',
    label: branch ? branchLabel(branch) : undefined,
  }
}

export function graphToFlow(
  graph: GraphJson,
  catalog: Map<string, NodeDescriptor>,
): { nodes: StepFlowNode[]; edges: Edge[] } {
  return {
    nodes: graph.nodes.map((n) => ({
      id: n.id,
      type: 'step',
      position: n.position,
      data: {
        label: n.label,
        nodeType: n.type,
        config: n.config ?? {},
        descriptor: catalog.get(n.type),
        extra: { retry_policy: n.retry_policy, on_error_mode: n.on_error_mode, enabled: n.enabled },
      },
    })),
    edges: graph.edges.map(toFlowEdge),
  }
}

export function flowToGraph(
  nodes: StepFlowNode[],
  edges: Edge[],
  viewport?: { x: number; y: number; zoom: number },
): GraphJson {
  return {
    schema_version: '1.0',
    viewport,
    variables: {},
    nodes: nodes.map((n) => ({
      id: n.id,
      type: n.data.nodeType,
      label: n.data.label,
      position: { x: Math.round(n.position.x), y: Math.round(n.position.y) },
      config: n.data.config,
      ...Object.fromEntries(Object.entries(n.data.extra).filter(([, v]) => v !== undefined)),
    })),
    edges: edges.map((e) => ({
      id: e.id,
      source: e.source,
      source_port: 'out',
      target: e.target,
      target_port: 'in',
      condition: e.sourceHandle && e.sourceHandle !== 'out' ? `branch:${e.sourceHandle}` : 'always',
    })),
  }
}

export function defaultConfig(desc: NodeDescriptor): Record<string, unknown> {
  const config: Record<string, unknown> = {}
  for (const f of desc.config_sdui_schema.fields ?? []) {
    if (f.default !== undefined) config[f.key] = f.default
  }
  return config
}

export function fieldVisible(field: Pick<SduiField, 'visible_when'>, config: Record<string, unknown>): boolean {
  if (!field.visible_when) return true
  return field.visible_when.in.includes(String(config[field.visible_when.key] ?? ''))
}

const WEEKDAYS = ['一', '二', '三', '四', '五', '六', '日']

export const WEEKDAY_OPTIONS = WEEKDAYS.map((d, i) => ({ value: String(i + 1), label: `周${d}` }))

/** Short second line under a step's name, e.g. "每天 04:00". */
export function configSummary(nodeType: string, config: Record<string, unknown>): string | null {
  switch (nodeType) {
    case 'trigger.schedule': {
      const at = String(config.at ?? '')
      if (config.mode === 'interval') {
        const m = Number(config.minutes ?? 0)
        return m % 60 === 0 ? `每 ${m / 60} 小时` : `每 ${m} 分钟`
      }
      if (config.mode === 'weekly') return `每周${WEEKDAYS[Number(config.weekday ?? 1) - 1] ?? ''} ${at}`
      return `每天 ${at}`
    }
    case 'ctrl.delay':
      return `${Number(config.seconds ?? 0)} 秒`
    case 'ctrl.branch':
      return config.when === 'issues' ? '发现问题时' : '有变化时'
    case 'notify.send':
      return config.when === 'issues' ? '发现问题时' : config.when === 'changed' ? '有变化时' : '每次'
    case 'system.cleanup_records':
      return `保留 ${Number(config.older_than_days ?? 30)} 天`
    default:
      return null
  }
}
