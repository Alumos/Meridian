import { useCallback, useEffect, useMemo, useState, type DragEvent } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { useNavigate } from '@tanstack/react-router'
import {
  Background,
  Controls,
  Panel,
  ReactFlow,
  ReactFlowProvider,
  addEdge,
  useReactFlow,
  type Connection,
  type Edge,
  type OnEdgesChange,
  type OnNodesChange,
} from '@xyflow/react'
import '@xyflow/react/dist/base.css'
import { Button, LinkButton } from '../components/Button'
import { WorkflowProgress } from './TasksPage'
import { notify } from '../components/Toaster'
import { AppShell } from '../components/AppShell'
import { ArrowLeftIcon, PlayIcon, TrashIcon, XIcon } from '../components/Icons'
import { Pager } from '../components/Pager'
import { Switch } from '../components/Switch'
import { GlassSelect } from '../components/GlassSelect'
import { HoverTip } from '../components/workflow/HoverTip'
import { NodeConfigForm } from '../components/workflow/NodeConfigForm'
import { StepNode } from '../components/workflow/StepNode'
import {
  CATEGORY_META,
  CATEGORY_ORDER,
  RUN_STATUS_META,
  branchLabel,
  defaultConfig,
  flowToGraph,
  graphToFlow,
  type StepFlowNode,
  type StepStatus,
} from '../components/workflow/graph'
import { anyErrorText, formatTime } from '../lib/format'
import {
  cancelWorkflowRun,
  deleteWorkflow,
  fetchLibraries,
  fetchNodeCatalog,
  fetchWorkflow,
  fetchWorkflowRun,
  fetchWorkflowRuns,
  runWorkflow,
  saveWorkflow,
  setWorkflowEnabled,
  subscribeServerEvents,
  type GraphIssue,
  type NodeDescriptor,
  type SessionUserInfo,
  type WorkflowRun,
  type WorkflowRunDetail,
  type WorkflowView,
} from '../lib/api'

const NODE_TYPES = { step: StepNode }
const DRAG_MIME = 'application/x-meridian-node'
const RUNS_PAGE_SIZE = 8

const EXEC_STATUS: Record<string, StepStatus> = {
  running: 'running',
  succeeded: 'succeeded',
  failed_fatal: 'failed',
  skipped: 'skipped',
  cancelled: 'cancelled',
}

function isActive(run?: WorkflowRun | null) {
  return run?.status === 'pending' || run?.status === 'running'
}

const errMessage = anyErrorText

export function WorkflowEditorPage({ user, workflowId }: { user: SessionUserInfo; workflowId: string }) {
  const catalogQuery = useQuery({ queryKey: ['workflows', 'nodes'], queryFn: fetchNodeCatalog, staleTime: Infinity })
  const workflowQuery = useQuery({ queryKey: ['workflows', workflowId], queryFn: () => fetchWorkflow(workflowId) })

  if (!catalogQuery.data || !workflowQuery.data) {
    return (
      <AppShell user={user} title="工作流">
        <p className="py-16 text-center text-xs" style={{ color: 'var(--mrd-text-secondary)' }}>
          {workflowQuery.isError ? errMessage(workflowQuery.error, '读取失败') : '正在读取工作流…'}
        </p>
      </AppShell>
    )
  }
  return (
    <ReactFlowProvider>
      <Editor
        key={workflowQuery.data.id}
        user={user}
        workflow={workflowQuery.data}
        catalog={catalogQuery.data}
      />
    </ReactFlowProvider>
  )
}

function Editor({
  user,
  workflow,
  catalog,
}: {
  user: SessionUserInfo
  workflow: WorkflowView
  catalog: NodeDescriptor[]
}) {
  const queryClient = useQueryClient()
  const navigate = useNavigate()
  const flow = useReactFlow()
  const catalogMap = useMemo(() => new Map(catalog.map((d) => [d.node_type, d])), [catalog])
  const initial = useMemo(() => graphToFlow(workflow.graph_json, catalogMap), [workflow.graph_json, catalogMap])

  const [nodes, setNodes] = useState<StepFlowNode[]>(initial.nodes)
  const [edges, setEdges] = useState<Edge[]>(initial.edges)
  const [name, setName] = useState(workflow.name)
  const [description, setDescription] = useState(workflow.description ?? '')
  const [issues, setIssues] = useState<GraphIssue[]>([])
  const [selectedRunId, setSelectedRunId] = useState<string | null>(workflow.last_run?.id ?? null)
  const [runsPage, setRunsPage] = useState(1)
  const [confirmDelete, setConfirmDelete] = useState(false)
  const [panelOpen, setPanelOpen] = useState(false)

  const snapshot = (n = nodes, e = edges, nm = name, ds = description) =>
    JSON.stringify([flowToGraph(n, e), nm.trim(), ds.trim()])
  const [saved, setSaved] = useState(() =>
    snapshot(initial.nodes, initial.edges, workflow.name, workflow.description ?? ''),
  )
  const dirty = snapshot() !== saved

  const librariesQuery = useQuery({ queryKey: ['libraries'], queryFn: fetchLibraries })
  const runsQuery = useQuery({
    queryKey: ['workflows', workflow.id, 'runs', runsPage],
    queryFn: () => fetchWorkflowRuns(workflow.id, runsPage, RUNS_PAGE_SIZE),
  })
  const runQuery = useQuery({
    queryKey: ['workflows', 'run', selectedRunId],
    queryFn: () => fetchWorkflowRun(selectedRunId!),
    enabled: selectedRunId !== null,
    refetchInterval: (q) => (isActive(q.state.data?.run) ? 1500 : false),
  })

  useEffect(
    () =>
      subscribeServerEvents({
        onWorkflowProgress: ({ workflow_id, run_id, progress }) => {
          if (workflow_id !== workflow.id) return
          queryClient.setQueryData<WorkflowRunDetail>(['workflows', 'run', run_id], (prev) => {
            if (!prev || !isActive(prev.run)) return prev
            return { ...prev, run: { ...prev.run, progress }, nodes: prev.nodes.map((node) =>
              node.node_id === progress.node_id && node.status === 'running' ? { ...node, progress } : node) }
          })
        },
        onWorkflowRun: (ev) => {
          if (ev.workflow_id !== workflow.id) return
          void queryClient.invalidateQueries({ queryKey: ['workflows', workflow.id, 'runs'] })
          void queryClient.invalidateQueries({ queryKey: ['workflows', 'run', ev.run_id] })
          void queryClient.invalidateQueries({ queryKey: ['workflows', 'list'] })
          void queryClient.invalidateQueries({ queryKey: ['workflows', workflow.id], exact: true })
        },
      }),
    [queryClient, workflow.id],
  )

  const selected = nodes.find((n) => n.selected) ?? null
  const runDetail = runQuery.data
  const execByNode = new Map(runDetail?.nodes.map((n) => [n.node_id, n]) ?? [])
  const issueByNode = new Map(issues.filter((i) => i.node_id).map((i) => [i.node_id!, i.message]))
  const runActive = isActive(runDetail?.run)

  const runningNodeId = runDetail?.run.status === 'running'
    ? runDetail.nodes.find((node) => node.status === 'running')?.node_id ?? (execByNode.size === 0 ? nextPendingNode(nodes, edges, execByNode) : null)
    : null
  const shownNodes = nodes.map((n) => {
    const exec = execByNode.get(n.id)
    const status: StepStatus | undefined =
      n.id === runningNodeId ? 'running' : exec ? EXEC_STATUS[exec.status] : undefined
    const progress = status === 'running' && runDetail?.run.progress?.node_id === n.id ? runDetail.run.progress : null
    const runNote = progress
      ? `${progress.current ?? '执行中'}${progress.total > 0 ? ` · ${progress.done} / ${progress.total}` : ''}`
      : exec
      ? exec.status === 'skipped'
        ? '本次未执行'
        : (exec.error_message ?? exec.outputs_json?.summary)
      : undefined
    return { ...n, data: { ...n.data, status, issue: issueByNode.get(n.id), runNote } }
  })

  const onNodesChange = useCallback<OnNodesChange<StepFlowNode>>(
    (changes) => setNodes((ns) => changes.applyTo(ns)),
    [],
  )
  const onEdgesChange = useCallback<OnEdgesChange>((changes) => setEdges((es) => changes.applyTo(es)), [])
  const onConnect = useCallback((c: Connection) => {
    const branch = c.sourceHandle && c.sourceHandle !== 'out' ? c.sourceHandle : null
    setEdges((es) =>
      addEdge(
        {
          ...c,
          id: `${c.source}-${c.sourceHandle ?? 'out'}-${c.target}`,
          label: branch ? branchLabel(branch) : undefined,
        },
        es.filter((e) => !(e.source === c.source && e.sourceHandle === c.sourceHandle && e.target === c.target)),
      ),
    )
  }, [])

  const updateNode = (id: string, patch: Partial<StepFlowNode['data']>) =>
    setNodes((ns) => ns.map((n) => (n.id === id ? { ...n, data: { ...n.data, ...patch } } : n)))

  const addNode = (desc: NodeDescriptor, position?: { x: number; y: number }) => {
    const existingTrigger = nodes.find((n) => n.data.descriptor?.category === 'trigger')
    if (desc.category === 'trigger' && existingTrigger) {
      updateNode(existingTrigger.id, {
        nodeType: desc.node_type,
        label: desc.display_name,
        descriptor: desc,
        config: defaultConfig(desc),
      })
      return
    }
    const id = `${desc.node_type.split('.').pop()}-${Date.now().toString(36)}`
    const anchor = selected ?? [...nodes].sort((a, b) => b.position.x - a.position.x)[0]
    const pos = position ?? (anchor ? { x: anchor.position.x + 220, y: anchor.position.y } : { x: 0, y: 80 })
    const node: StepFlowNode = {
      id,
      type: 'step',
      position: pos,
      selected: true,
      data: { label: desc.display_name, nodeType: desc.node_type, config: defaultConfig(desc), descriptor: desc, extra: {} },
    }
    setNodes((ns) => [...ns.map((n) => ({ ...n, selected: false })), node])
    if (!position) {
      window.setTimeout(() => void flow.fitView({ maxZoom: 1, padding: 0.15, duration: 250 }), 50)
    }
    if (!position && anchor && desc.inputs.length > 0) {
      const handle = anchor.data.descriptor?.branches[0]?.id ?? 'out'
      setEdges((es) => [
        ...es,
        {
          id: `${anchor.id}-${handle}-${id}`,
          source: anchor.id,
          sourceHandle: handle,
          target: id,
          targetHandle: 'in',
          label: handle !== 'out' ? branchLabel(handle) : undefined,
        },
      ])
    }
  }

  const onDrop = (event: DragEvent) => {
    event.preventDefault()
    const type = event.dataTransfer.getData(DRAG_MIME)
    const desc = catalogMap.get(type)
    if (!desc) return
    addNode(desc, flow.screenToFlowPosition({ x: event.clientX - 88, y: event.clientY - 20 }))
  }

  const saveMutation = useMutation({
    mutationFn: async () => {
      const res = await saveWorkflow(workflow.id, {
        name: name.trim(),
        description: description.trim() || null,
        graph: flowToGraph(nodes, edges, flow.getViewport()),
      })
      setIssues(res.issues)
      if (res.workflow) {
        setSaved(snapshot())
        queryClient.setQueryData(['workflows', workflow.id], res.workflow)
        void queryClient.invalidateQueries({ queryKey: ['workflows', 'list'] })
        void queryClient.invalidateQueries({ queryKey: ['settings', 'media-probe'] })
      }
      return res
    },
    onSuccess: (res) => {
      if (res.workflow) notify({ kind: 'ok', text: '已保存' })
    },
    onError: (err) => notify({ kind: 'err', text: errMessage(err, '保存失败') }),
  })

  const runMutation = useMutation({
    mutationFn: async () => {
      if (dirty) {
        const res = await saveMutation.mutateAsync()
        if (!res.workflow) return null
      }
      return runWorkflow(workflow.id)
    },
    onSuccess: (run) => {
      if (!run) return
      setPanelOpen(true)
      setSelectedRunId(run.id)
      setRunsPage(1)
      void queryClient.invalidateQueries({ queryKey: ['workflows', workflow.id, 'runs'] })
    },
    onError: (err) => notify({ kind: 'err', text: errMessage(err, '运行失败') }),
  })

  const enabledMutation = useMutation({
    mutationFn: (enabled: boolean) => setWorkflowEnabled(workflow.id, enabled),
    onSuccess: (wf) => {
      queryClient.setQueryData(['workflows', workflow.id], wf)
      void queryClient.invalidateQueries({ queryKey: ['workflows', 'list'] })
    },
    onError: (err) => notify({ kind: 'err', text: errMessage(err, '操作失败') }),
  })

  const deleteMutation = useMutation({
    mutationFn: () => deleteWorkflow(workflow.id),
    onSuccess: () => {
      void queryClient.invalidateQueries({ queryKey: ['workflows', 'list'] })
      void navigate({ to: '/automation' })
    },
    onError: (err) => notify({ kind: 'err', text: errMessage(err, '删除失败') }),
  })

  const cancelMutation = useMutation({
    mutationFn: (runId: string) => cancelWorkflowRun(runId),
    onSuccess: () => void runQuery.refetch(),
    onError: (err) => notify({ kind: 'err', text: errMessage(err, '取消失败') }),
  })

  const grouped = CATEGORY_ORDER.map((cat) => ({ cat, items: catalog.filter((d) => d.category === cat) })).filter(
    (g) => g.items.length > 0,
  )

  return (
    <AppShell
      user={user}
      title={name.trim() || '未命名工作流'}
      subtitle={workflow.next_run_at ? `${workflow.trigger_summary} · 下次 ${formatTime(workflow.next_run_at)}` : workflow.trigger_summary}
      headerActions={
        <div className="flex flex-wrap items-center gap-2">
          <LinkButton to="/automation">
            <ArrowLeftIcon size={13} />
            <span>返回</span>
          </LinkButton>
          <span className="flex items-center gap-2 px-1 text-xs" style={{ color: 'var(--mrd-text-secondary)' }}>
            <Switch
              label="启用"
              checked={workflow.enabled}
              disabled={enabledMutation.isPending}
              onChange={(v) => enabledMutation.mutate(v)}
            />
            启用
          </span>
          <Button disabled={!dirty || saveMutation.isPending} onClick={() => saveMutation.mutate()}>
            {saveMutation.isPending ? '保存中…' : '保存'}
          </Button>
          <Button variant="primary" disabled={runMutation.isPending || runActive} onClick={() => runMutation.mutate()}>
            <PlayIcon size={12} />
            <span>{runActive ? '运行中' : '立即运行'}</span>
          </Button>
        </div>
      }
    >
      <div className="grid gap-4 lg:grid-cols-[10rem_minmax(0,1fr)]">
        <aside className="mrd-surface space-y-4 rounded-[22px] p-3 lg:sticky lg:top-24 lg:self-start">
          {grouped.map(({ cat, items }) => (
            <div key={cat} className="space-y-1">
              <p className="px-2 text-[11px] font-medium" style={{ color: 'var(--mrd-text-tertiary)' }}>
                {CATEGORY_META[cat].label}
              </p>
              {items.map((d) => (
                <HoverTip key={d.node_type} content={d.description}>
                  <button
                    type="button"
                    draggable
                    onDragStart={(e) => {
                      e.dataTransfer.setData(DRAG_MIME, d.node_type)
                      e.dataTransfer.effectAllowed = 'move'
                    }}
                    onClick={() => addNode(d)}
                    className="flex w-full cursor-grab items-center gap-2 rounded-xl px-2 py-1.5 text-left text-xs transition-colors hover:bg-black/5 dark:hover:bg-white/10"
                  >
                    <span className="h-2 w-2 shrink-0 rounded-full" style={{ backgroundColor: CATEGORY_META[cat].color }} />
                    <span className="truncate">{d.display_name}</span>
                  </button>
                </HoverTip>
              ))}
            </div>
          ))}
        </aside>

        <div className="space-y-3">
          {issues.length > 0 && (
            <div
              className="space-y-1 rounded-2xl border px-4 py-2.5 text-xs"
              style={{ borderColor: 'var(--mrd-danger)', backgroundColor: 'var(--mrd-danger-soft)', color: 'var(--mrd-danger)' }}
            >
              {issues.map((i, idx) => (
                <button
                  key={idx}
                  type="button"
                  className="block cursor-pointer text-left hover:underline"
                  onClick={() => {
                    if (!i.node_id) return
                    setNodes((ns) => ns.map((n) => ({ ...n, selected: n.id === i.node_id })))
                    void flow.fitView({ nodes: [{ id: i.node_id }], maxZoom: 1.1, duration: 300 })
                  }}
                >
                  {i.message}
                </button>
              ))}
            </div>
          )}
          <div
            className="mrd-surface mrd-flow h-[calc(100vh-12rem)] min-h-[480px] overflow-hidden rounded-[22px]"
            onDragOver={(e) => {
              e.preventDefault()
              e.dataTransfer.dropEffect = 'move'
            }}
            onDrop={onDrop}
          >
            <ReactFlow
              nodes={shownNodes}
              edges={edges}
              nodeTypes={NODE_TYPES}
              onNodesChange={onNodesChange}
              onEdgesChange={onEdgesChange}
              onConnect={onConnect}
              isValidConnection={(c) => c.source !== c.target}
              fitView
              fitViewOptions={{ maxZoom: 1, padding: 0.15 }}
              minZoom={0.3}
              maxZoom={1.6}
              deleteKeyCode={['Backspace', 'Delete']}
              defaultEdgeOptions={{ type: 'smoothstep' }}
            >
              <Background gap={20} size={1.2} />
              <Controls showInteractive={false} />
              {selected || panelOpen ? (
                <Panel
                  position="top-right"
                  className="nowheel nodrag nopan mrd-surface w-72 space-y-4 overflow-y-auto rounded-[20px] p-4"
                  style={{ maxHeight: 'calc(100% - 30px)', backgroundColor: 'var(--mrd-bg-popover)' }}
                >
                {selected ? (
                  <NodePanel
                    node={selected}
                    libraries={librariesQuery.data ?? []}
                    onClose={() => setNodes((ns) => ns.map((n) => ({ ...n, selected: false })))}
                    onChange={(patch) => updateNode(selected.id, patch)}
                    onDelete={() => {
                      setNodes((ns) => ns.filter((n) => n.id !== selected.id))
                      setEdges((es) => es.filter((e) => e.source !== selected.id && e.target !== selected.id))
                    }}
                  />
                ) : (
                  <>
                    <div className="space-y-2">
                      <div className="flex justify-end">
                        <button
                          type="button"
                          aria-label="收起"
                          onClick={() => setPanelOpen(false)}
                          className="cursor-pointer opacity-60 hover:opacity-100"
                        >
                          <XIcon size={14} />
                        </button>
                      </div>
                      <input
                        value={name}
                        maxLength={40}
                        onChange={(e) => setName(e.target.value)}
                        aria-label="名称"
                        className="mrd-input mrd-input-sm font-semibold"
                      />
                      <textarea
                        value={description}
                        maxLength={200}
                        rows={2}
                        onChange={(e) => setDescription(e.target.value)}
                        aria-label="说明"
                        placeholder="说明"
                        className="mrd-input mrd-input-sm resize-none"
                      />
                    </div>
                    <RunHistory
                      runs={runsQuery.data?.items ?? []}
                      total={runsQuery.data?.total ?? 0}
                      page={runsPage}
                      onPage={setRunsPage}
                      selectedId={selectedRunId}
                      onSelect={(id) => setSelectedRunId(id === selectedRunId ? null : id)}
                      detail={runDetail}
                      onCancel={(id) => cancelMutation.mutate(id)}
                    />
                    {!workflow.is_system_template && (
                      <Button
                        variant={confirmDelete ? 'danger' : 'danger-soft'}
                        disabled={deleteMutation.isPending}
                        onClick={() => (confirmDelete ? deleteMutation.mutate() : setConfirmDelete(true))}
                        onBlur={() => setConfirmDelete(false)}
                      >
                        <TrashIcon size={12} />
                        <span>{confirmDelete ? '确认删除工作流' : '删除工作流'}</span>
                      </Button>
                    )}
                  </>
                )}
                </Panel>
              ) : (
                <Panel position="top-right">
                  <button
                    type="button"
                    onClick={() => setPanelOpen(true)}
                    className="cursor-pointer rounded-full border px-3.5 py-1.5 text-xs font-medium"
                    style={{
                      backgroundColor: 'var(--mrd-bg-popover)',
                      borderColor: 'var(--mrd-border-subtle)',
                      boxShadow: 'var(--mrd-shadow-card)',
                    }}
                  >
                    运行记录
                  </button>
                </Panel>
              )}
            </ReactFlow>
          </div>
        </div>

      </div>
    </AppShell>
  )
}

/** First not-yet-recorded node whose upstream has all been recorded (the one running now). */
function nextPendingNode(nodes: StepFlowNode[], edges: Edge[], done: Map<string, unknown>): string | null {
  for (const n of nodes) {
    if (done.has(n.id)) continue
    const incoming = edges.filter((e) => e.target === n.id)
    if (incoming.length === 0 ? n.data.descriptor?.category === 'trigger' : incoming.every((e) => done.has(e.source))) {
      return n.id
    }
  }
  return null
}

function formatDuration(run: WorkflowRun) {
  if (!run.finished_at) return null
  const ms = new Date(run.finished_at).getTime() - new Date(run.started_at).getTime()
  return ms < 1000 ? `${ms} 毫秒` : ms < 60_000 ? `${(ms / 1000).toFixed(1)} 秒` : `${Math.round(ms / 60_000)} 分钟`
}

const ERROR_MODES = [
  { value: 'fail_item', label: '停止并标记失败' },
  { value: 'continue', label: '继续后面的步骤' },
]

function NodePanel({
  node,
  libraries,
  onClose,
  onChange,
  onDelete,
}: {
  node: StepFlowNode
  libraries: Parameters<typeof NodeConfigForm>[0]['libraries']
  onClose: () => void
  onChange: (patch: Partial<StepFlowNode['data']>) => void
  onDelete: () => void
}) {
  const desc = node.data.descriptor
  const isTrigger = desc?.category === 'trigger'
  const retry = node.data.extra.retry_policy ?? { max_attempts: 3, backoff_base_sec: 10 }
  return (
    <div className="space-y-4">
      <div className="flex items-center justify-between gap-2">
        <span
          className="rounded-full px-2.5 py-0.5 text-[11px] font-medium"
          style={{ backgroundColor: 'var(--mrd-bg-subtle)', color: 'var(--mrd-text-secondary)' }}
        >
          {desc?.display_name ?? node.data.nodeType}
        </span>
        <button type="button" aria-label="关闭" onClick={onClose} className="cursor-pointer opacity-60 hover:opacity-100">
          <XIcon size={14} />
        </button>
      </div>
      <input
        value={node.data.label}
        maxLength={20}
        onChange={(e) => onChange({ label: e.target.value })}
        aria-label="步骤名称"
        className="mrd-input mrd-input-sm font-semibold"
      />
      <NodeConfigForm
        fields={desc?.config_sdui_schema.fields ?? []}
        config={node.data.config}
        libraries={libraries}
        onChange={(config) => onChange({ config })}
      />
      {!isTrigger && desc?.category !== 'control' && (
        <div className="grid grid-cols-2 gap-2">
          <label className="block space-y-1.5">
            <span className="text-[11px] font-medium" style={{ color: 'var(--mrd-text-tertiary)' }}>
              失败重试
            </span>
            <input
              type="number"
              min={1}
              max={5}
              value={retry.max_attempts}
              onChange={(e) =>
                onChange({
                  extra: {
                    ...node.data.extra,
                    retry_policy: { ...retry, max_attempts: Math.min(5, Math.max(1, Number(e.target.value))) },
                  },
                })
              }
              className="mrd-input mrd-input-sm"
            />
          </label>
          <label className="block space-y-1.5">
            <span className="text-[11px] font-medium" style={{ color: 'var(--mrd-text-tertiary)' }}>
              仍失败时
            </span>
            <GlassSelect
              size="sm"
              ariaLabel="仍失败时"
              value={node.data.extra.on_error_mode === 'continue' ? 'continue' : 'fail_item'}
              options={ERROR_MODES}
              onChange={(v) =>
                onChange({ extra: { ...node.data.extra, on_error_mode: v as 'fail_item' | 'continue' } })
              }
            />
          </label>
        </div>
      )}
      <Button variant="danger-soft" onClick={onDelete}>
        <TrashIcon size={12} />
        <span>删除步骤</span>
      </Button>
    </div>
  )
}

function RunHistory({
  runs,
  total,
  page,
  onPage,
  selectedId,
  onSelect,
  detail,
  onCancel,
}: {
  runs: WorkflowRun[]
  total: number
  page: number
  onPage: (p: number) => void
  selectedId: string | null
  onSelect: (id: string) => void
  detail?: Awaited<ReturnType<typeof fetchWorkflowRun>>
  onCancel: (id: string) => void
}) {
  if (runs.length === 0) {
    return (
      <p className="py-6 text-center text-xs" style={{ color: 'var(--mrd-text-tertiary)' }}>
        还没有运行记录
      </p>
    )
  }
  return (
    <div className="space-y-2">
      <p className="text-[11px] font-medium" style={{ color: 'var(--mrd-text-tertiary)' }}>
        运行记录
      </p>
      {runs.map((run) => {
        const meta = RUN_STATUS_META[run.status]
        const open = run.id === selectedId
        return (
          <div
            key={run.id}
            className="rounded-xl border px-3 py-2"
            style={{
              borderColor: open ? 'var(--mrd-accent)' : 'var(--mrd-border-subtle)',
              backgroundColor: open ? 'var(--mrd-accent-soft)' : 'transparent',
            }}
          >
            <button type="button" onClick={() => onSelect(run.id)} className="w-full cursor-pointer text-left">
              <div className="flex items-center gap-2 text-xs">
                <span className="h-1.5 w-1.5 shrink-0 rounded-full" style={{ backgroundColor: meta.color }} />
                <span className="font-medium" style={{ color: meta.color }}>
                  {meta.label}
                </span>
                <span style={{ color: 'var(--mrd-text-tertiary)' }}>
                  {run.trigger_kind === 'schedule' ? '定时' : '手动'} · {formatTime(run.started_at)}
                </span>
                <span className="ml-auto shrink-0 text-[11px]" style={{ color: 'var(--mrd-text-tertiary)' }}>
                  {formatDuration(run)}
                </span>
              </div>
              {run.summary && (
                <p
                  className={`mt-1 text-[11px] leading-relaxed ${open ? '' : 'line-clamp-2'}`}
                  style={{ color: 'var(--mrd-text-secondary)' }}
                >
                  {run.summary}
                </p>
              )}
            </button>
            {open && detail && (
              <div className="mt-2 space-y-1 border-t pt-2" style={{ borderColor: 'var(--mrd-border-subtle)' }}>
                {detail.run.status === 'running' && <WorkflowProgress progress={detail.run.progress} />}
                {detail.logs.map((l) => (
                  <p
                    key={l.id}
                    className="text-[11px] leading-relaxed"
                    style={{
                      color:
                        l.level === 'error'
                          ? 'var(--mrd-danger)'
                          : l.level === 'warn'
                            ? 'var(--mrd-warning)'
                            : 'var(--mrd-text-secondary)',
                    }}
                  >
                    {l.message}
                  </p>
                ))}
                {isActive(detail.run) && !detail.run.cancel_requested && (
                  <Button variant="danger-soft" size="sm" onClick={() => onCancel(detail.run.id)}>
                    取消运行
                  </Button>
                )}
              </div>
            )}
          </div>
        )
      })}
      <Pager page={page} pageSize={RUNS_PAGE_SIZE} total={total} onChange={onPage} />
    </div>
  )
}
