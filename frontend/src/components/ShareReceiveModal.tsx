import { useEffect, useMemo, useRef, useState } from 'react'
import { useMutation, useQuery } from '@tanstack/react-query'
import { Button } from './Button'
import { Switch } from './Switch'
import { Dialog } from './Dialog'
import { CheckIcon, ChevronRightIcon, FileIcon, FolderIcon, LinkIcon } from './Icons'
import { PathPickerModal } from './PathPickerModal'
import { errorText } from '../lib/format'
import {
  fetchAccounts,
  fetchCloudWorkspace,
  fetchPlugins,
  formatBytes,
  ingestShare,
  isPluginDrive,
  listShare,
  precheckReleases,
  receiveShare,
  sendRequestLink,
  type MediaRequest,
  type PrecheckResult,
  type ShareEntry,
  type ShareListPage,
  SHARE_DIRECT_PLUGIN_ID,
} from '../lib/api'

interface Crumb {
  cid: string
  name: string
}

interface Target {
  cid: string
  label: string
}

const VIDEO_RE = /\.(mkv|mp4|ts|m2ts|mov|avi|flv|wmv|webm|rmvb|iso)$/i

const VERDICT_CHIP: Partial<Record<PrecheckResult['verdict'], { label: string; tone: 'muted' | 'accent' }>> = {
  upgrade: { label: '洗版', tone: 'accent' },
  not_better: { label: '库内更优', tone: 'muted' },
  stop_reached: { label: '库内更优', tone: 'muted' },
  locked: { label: '已锁定', tone: 'muted' },
  excluded: { label: '排除', tone: 'muted' },
}

export function ShareReceiveModal({
  accountId,
  currentDir,
  initialLink,
  request,
  onClose,
  onReceived,
}: {
  accountId: string
  currentDir: Target
  /** Opened right away, e.g. a share found by resource search. */
  initialLink?: string
  /** Taken for this media request: identified as its title, in a folder of its own. */
  request?: MediaRequest
  onClose: () => void
  onReceived: () => void
}) {
  const [linkInput, setLinkInput] = useState(initialLink ?? '')
  const [codeInput, setCodeInput] = useState('')
  const [share, setShare] = useState<{ link: string; receiveCode?: string; title: string } | null>(null)
  const [crumbs, setCrumbs] = useState<Crumb[]>([])
  const [entries, setEntries] = useState<ShareEntry[]>([])
  const [listMeta, setListMeta] = useState<ShareListPage | null>(null)
  const [selected, setSelected] = useState<Map<string, { entry: ShareEntry; at: Crumb }>>(() => new Map())
  const [target, setTarget] = useState<Target | null>(null)
  const [organizeAfter, setOrganizeAfter] = useState(true)
  const [pickerOpen, setPickerOpen] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [done, setDone] = useState<{ count: number; organizing: boolean; ingest?: boolean; wholeDir?: boolean; saved?: boolean; activity?: string | null } | null>(null)

  const accountsQuery = useQuery({ queryKey: ['accounts', 'list'], queryFn: fetchAccounts })
  const onDrive = isPluginDrive(accountsQuery.data?.find((a) => a.id === accountId))
  const workspaceQuery = useQuery({
    queryKey: ['settings', 'cloud-workspace', accountId],
    queryFn: () => fetchCloudWorkspace(accountId),
  })
  const pluginsQuery = useQuery({ queryKey: ['plugins'], queryFn: fetchPlugins })
  const directIngestEnabled =
    !onDrive &&
    (pluginsQuery.data?.instances.some((i) => i.plugin_id === SHARE_DIRECT_PLUGIN_ID && i.enabled) ?? false)
  const pendingDir = useMemo<Target | null>(() => {
    const ws = workspaceQuery.data
    if (!ws?.pending_cid || (ws.account_id && ws.account_id !== accountId)) return null
    return { cid: ws.pending_cid, label: ws.pending_path?.split(' / ').pop() || '待整理目录' }
  }, [workspaceQuery.data, accountId])
  const effectiveTarget = target ?? pendingDir ?? currentDir
  const targetIsRoot = effectiveTarget.cid === '0'

  const listMutation = useMutation({
    mutationFn: (args: { link: string; receiveCode?: string; cid: string; page: number }) =>
      listShare({
        account_id: accountId,
        link: args.link,
        receive_code: args.receiveCode,
        cid: args.cid,
        page: args.page,
        page_size: 200,
      }),
    onMutate: () => setError(null),
    onError: (err) => setError(errorText(err, '无法打开这个分享链接')),
  })

  function openShare() {
    const link = linkInput.trim()
    if (!link) return
    const receiveCode = codeInput.trim() || undefined
    listMutation.mutate(
      { link, receiveCode, cid: '0', page: 1 },
      {
        onSuccess: (res) => {
          const title = res.title || '分享内容'
          setShare({ link, receiveCode: receiveCode ?? res.receive_code ?? undefined, title })
          setCrumbs([{ cid: '0', name: title }])
          setEntries(res.entries)
          setListMeta(res)
          setSelected(new Map())
        },
      },
    )
  }

  const autoOpened = useRef(false)
  useEffect(() => {
    if (initialLink && !autoOpened.current) {
      autoOpened.current = true
      openShare()
    }
  })

  function navigate(next: Crumb[]) {
    if (!share) return
    const cid = next[next.length - 1].cid
    listMutation.mutate(
      { link: share.link, receiveCode: share.receiveCode, cid, page: 1 },
      {
        onSuccess: (res) => {
          setCrumbs(next)
          setEntries(res.entries)
          setListMeta(res)
        },
      },
    )
  }

  function loadMore() {
    if (!share || !listMeta) return
    listMutation.mutate(
      {
        link: share.link,
        receiveCode: share.receiveCode,
        cid: listMeta.cid,
        page: listMeta.page + 1,
      },
      {
        onSuccess: (res) => {
          setEntries((prev) => [...prev, ...res.entries])
          setListMeta(res)
        },
      },
    )
  }

  const here = crumbs[crumbs.length - 1]

  const checkable = entries.filter((e) => e.is_dir || VIDEO_RE.test(e.name))
  const precheckQuery = useQuery({
    queryKey: ['share-precheck', here?.name, checkable.map((e) => e.id)],
    queryFn: () => precheckReleases(checkable.map((e) => ({ name: e.name, parent: here?.name }))),
    enabled: checkable.length > 0,
    staleTime: Infinity,
    retry: false,
  })
  const verdicts = new Map<string, PrecheckResult>()
  precheckQuery.data?.forEach((r, i) => {
    if (checkable[i]) verdicts.set(checkable[i].id, r)
  })
  const admitted = entries.filter((e) => e.is_dir || verdicts.get(e.id)?.admits !== false)

  function toggle(entry: ShareEntry) {
    setSelected((prev) => {
      const next = new Map(prev)
      if (next.has(entry.id)) next.delete(entry.id)
      else next.set(entry.id, { entry, at: here })
      return next
    })
  }

  const allSelected = admitted.length > 0 && admitted.every((e) => selected.has(e.id))
  function toggleAll() {
    setSelected((prev) => {
      const next = new Map(prev)
      for (const e of admitted) {
        if (allSelected) next.delete(e.id)
        else next.set(e.id, { entry: e, at: here })
      }
      return next
    })
  }

  /** Sends what was chosen in one folder of the share, or all of the folder, for the request. */
  async function sendForRequest(r: MediaRequest, direct: boolean, at: Crumb, fileIds: string[]) {
    const { activity } = await sendRequestLink(r.id, {
      link: share!.link,
      receive_code: share!.receiveCode,
      direct,
      cid: at.cid,
      dir_name: at.cid === '0' ? undefined : at.name,
      file_ids: fileIds,
    })
    return activity
  }

  const receiveMutation = useMutation({
    mutationFn: async () => {
      if (request) return { activity: await sendForRequest(request, false, crumbs[0], [...selected.keys()]) }
      const res = await receiveShare({
        account_id: accountId,
        link: share!.link,
        receive_code: share!.receiveCode,
        file_ids: [...selected.keys()],
        target_cid: effectiveTarget.cid,
        organize_after: organizeAfter && !targetIsRoot,
      })
      return { count: res.received, organizing: res.organize_task !== null }
    },
    onMutate: () => setError(null),
    onSuccess: (res) => {
      setDone({ count: selected.size, organizing: false, ...res })
      onReceived()
    },
    onError: (err) => setError(errorText(err, '转存失败')),
  })

  const ingestMutation = useMutation({
    mutationFn: async () => {
      if (request && selected.size === 0) {
        const activity = await sendForRequest(request, true, here, [])
        return { count: 0, activity }
      }
      if (selected.size === 0) {
        const { saved } = await ingestShare({
          account_id: accountId,
          link: share!.link,
          receive_code: share!.receiveCode,
          cid: here.cid,
          dir_name: here.cid === '0' ? undefined : here.name,
          file_ids: [],
        })
        return { count: listMeta?.total ?? entries.length, wholeDir: true, saved }
      }
      const groups = new Map<string, { at: Crumb; ids: string[] }>()
      for (const [id, { at }] of selected) {
        const group = groups.get(at.cid) ?? { at, ids: [] }
        group.ids.push(id)
        groups.set(at.cid, group)
      }
      if (request) {
        let activity: string | null = null
        for (const { at, ids } of groups.values()) activity = await sendForRequest(request, true, at, ids)
        return { count: selected.size, activity }
      }
      let saved = false
      for (const { at, ids } of groups.values()) {
        const res = await ingestShare({
          account_id: accountId,
          link: share!.link,
          receive_code: share!.receiveCode,
          cid: at.cid,
          dir_name: at.cid === '0' ? undefined : at.name,
          file_ids: ids,
        })
        saved = res.saved
      }
      return { count: selected.size, wholeDir: false, saved }
    },
    onMutate: () => setError(null),
    onSuccess: (result) => {
      setDone('saved' in result ? { ...result, organizing: true, ingest: !result.saved } : { ...result, organizing: false })
      onReceived()
    },
    onError: (err) => setError(errorText(err, '直连入库失败')),
  })
  const busy = receiveMutation.isPending || ingestMutation.isPending

  const hasMore = listMeta !== null && entries.length < listMeta.total

  return (
    <Dialog
      onClose={onClose}
      title={share?.title ?? '转存分享'}
      width="lg"
      toolbar={
        share && !done ? (
          <nav className="flex min-w-0 items-center gap-1 overflow-x-auto text-xs">
            {crumbs.map((c, idx) => (
              <span key={c.cid} className="flex shrink-0 items-center gap-1">
                {idx > 0 && <ChevronRightIcon size={12} style={{ color: 'var(--mrd-text-tertiary)' }} />}
                <button
                  type="button"
                  disabled={idx === crumbs.length - 1}
                  onClick={() => navigate(crumbs.slice(0, idx + 1))}
                  className="max-w-[12rem] cursor-pointer truncate rounded-md px-1 py-0.5 disabled:cursor-default"
                  style={{
                    color:
                      idx === crumbs.length - 1 ? 'var(--mrd-text-primary)' : 'var(--mrd-text-secondary)',
                  }}
                >
                  {idx === 0 ? '全部' : c.name}
                </button>
              </span>
            ))}
          </nav>
        ) : null
      }
      footer={
        share && !done ? (
          <div className="w-full space-y-3">
            {error && <ErrorLine text={error} />}
            {request ? null : (
            <div className="flex flex-wrap items-center justify-between gap-3 text-xs">
              <button
                type="button"
                onClick={() => setPickerOpen(true)}
                className="inline-flex min-w-0 cursor-pointer items-center gap-1.5 rounded-lg px-2 py-1 hover:bg-black/5 dark:hover:bg-white/10"
              >
                <span style={{ color: 'var(--mrd-text-tertiary)' }}>保存到</span>
                <FolderIcon size={14} style={{ color: 'var(--mrd-accent)' }} />
                <span className="max-w-[11rem] truncate font-medium">{effectiveTarget.label}</span>
              </button>
              <label
                className="inline-flex items-center gap-2"
                style={{ opacity: targetIsRoot ? 0.45 : 1 }}
                title={targetIsRoot ? '根目录不支持自动整理' : undefined}
              >
                <span style={{ color: 'var(--mrd-text-secondary)' }}>转存后自动整理</span>
                <Switch
                  label="转存后自动整理"
                  checked={organizeAfter && !targetIsRoot}
                  disabled={targetIsRoot}
                  onChange={setOrganizeAfter}
                />
              </label>
            </div>
            )}
            {directIngestEnabled && hasMore && selected.size > 0 && (
              <p className="text-xs" style={{ color: 'var(--mrd-text-secondary)' }}>
                直连入库已选只处理勾选项；取消勾选即可入库整个当前目录，无需逐页加载。
              </p>
            )}
            <div className="flex flex-wrap gap-2">
              {directIngestEnabled && (
                <Button
                  disabled={(selected.size === 0 && entries.length === 0) || busy || listMutation.isPending}
                  onClick={() => ingestMutation.mutate()}
                  title="不转存到网盘，播放时通过分享直链读取"
                >
                  {ingestMutation.isPending
                    ? '正在提交…'
                    : selected.size > 0
                      ? `直连入库已选（${selected.size} 项）`
                      : `直连入库全部（${listMeta?.total ?? entries.length} 项）`}
                </Button>
              )}
              <Button
                variant="primary"
                className="flex-1"
                disabled={selected.size === 0 || busy}
                onClick={() => receiveMutation.mutate()}
              >
                {receiveMutation.isPending
                  ? '正在转存…'
                  : selected.size > 0
                    ? `转存 ${selected.size} 项`
                    : '选择要转存的内容'}
              </Button>
            </div>
          </div>
        ) : null
      }
    >
      {done ? (
        <div className="flex flex-col items-center gap-3 pb-2 pt-2 text-center">
          <div
            className="flex h-12 w-12 items-center justify-center rounded-full"
            style={{ backgroundColor: 'var(--mrd-success-soft)', color: 'var(--mrd-success)' }}
          >
            <CheckIcon size={22} />
          </div>
          <p className="text-sm font-semibold">
            {done.activity
              ? done.activity
              : done.ingest
              ? done.wholeDir ? '已提交整个目录的直连入库任务' : `已提交 ${done.count} 项直连入库任务`
              : done.saved
                ? `分享不是长期有效，已转存 ${done.count} 项到待整理目录`
                : `已转存 ${done.count} 项到「${effectiveTarget.label}」`}
          </p>
          {done.organizing && (
            <p className="text-xs" style={{ color: 'var(--mrd-text-secondary)' }}>
              {done.ingest ? '大分享会自动分批续扫，跳过无变化的已入库文件。不占网盘空间，可在任务记录查看结果。' : '稍后会自动整理入库'}
            </p>
          )}
          <Button variant="primary" className="mt-2" onClick={onClose}>
            完成
          </Button>
        </div>
      ) : !share ? (
        <form
          className="space-y-3"
          onSubmit={(e) => {
            e.preventDefault()
            openShare()
          }}
        >
          <textarea
            autoFocus
            value={linkInput}
            onChange={(e) => setLinkInput(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === 'Enter' && !e.shiftKey && !e.nativeEvent.isComposing) {
                e.preventDefault()
                openShare()
              }
            }}
            rows={3}
            placeholder="粘贴分享链接或整段分享文字"
            className="mrd-input resize-none"
          />
          <div className="flex items-center gap-2">
            <input
              value={codeInput}
              onChange={(e) => setCodeInput(e.target.value)}
              maxLength={4}
              placeholder="访问码（可选）"
              className="mrd-input w-36"
            />
            <Button
              type="submit"
              variant="primary"
              className="ml-auto"
              disabled={!linkInput.trim() || listMutation.isPending}
            >
              <LinkIcon size={14} />
              <span>{listMutation.isPending ? '正在打开…' : '打开'}</span>
            </Button>
          </div>
          {error && <ErrorLine text={error} />}
        </form>
      ) : (
        <div className="-mx-3">
          {entries.length > 0 && (
            <label className="flex cursor-pointer items-center gap-3 rounded-xl px-3 py-2 text-xs">
              <Checkbox checked={allSelected} onChange={toggleAll} />
              <span style={{ color: 'var(--mrd-text-secondary)' }}>全选已加载（{entries.length} / 共 {listMeta?.total ?? entries.length} 项）</span>
            </label>
          )}
          {entries.map((entry) => (
            <div
              key={entry.id}
              className="flex items-center gap-3 rounded-xl px-3 py-2 text-xs hover:bg-black/[0.03] dark:hover:bg-white/[0.04]"
            >
              <Checkbox checked={selected.has(entry.id)} onChange={() => toggle(entry)} />
              <button
                type="button"
                onClick={() =>
                  entry.is_dir
                    ? navigate([...crumbs, { cid: entry.id, name: entry.name }])
                    : toggle(entry)
                }
                className="flex min-w-0 flex-1 cursor-pointer items-center gap-2.5 text-left"
              >
                <span style={{ color: entry.is_dir ? 'var(--mrd-accent)' : 'var(--mrd-text-tertiary)' }}>
                  {entry.is_dir ? <FolderIcon size={16} /> : <FileIcon size={16} />}
                </span>
                <span className="min-w-0 flex-1 truncate">{entry.name}</span>
                <VerdictChip result={verdicts.get(entry.id)} />
                <span className="shrink-0" style={{ color: 'var(--mrd-text-tertiary)' }}>
                  {entry.is_dir ? <ChevronRightIcon size={13} /> : formatBytes(entry.size_bytes)}
                </span>
              </button>
            </div>
          ))}
          {entries.length === 0 && !listMutation.isPending && (
            <p className="px-3 py-8 text-center text-xs" style={{ color: 'var(--mrd-text-tertiary)' }}>
              空文件夹
            </p>
          )}
          {hasMore && (
            <button
              type="button"
              disabled={listMutation.isPending}
              onClick={loadMore}
              className="mx-auto my-2 block cursor-pointer rounded-lg px-3 py-1 text-xs"
              style={{ color: 'var(--mrd-accent)' }}
            >
              {listMutation.isPending ? '加载中…' : '加载更多'}
            </button>
          )}
        </div>
      )}

      <PathPickerModal
        open={pickerOpen}
        onClose={() => setPickerOpen(false)}
        sourceType="p115"
        accountId={accountId}
        initialPath={effectiveTarget.cid}
        title="选择保存位置"
        confirmLabel="保存到这里"
        onSelect={(choice) => {
          setTarget({ cid: choice.id || choice.path, label: choice.name || choice.displayPath })
          setPickerOpen(false)
        }}
      />
    </Dialog>
  )
}

function VerdictChip({ result }: { result?: PrecheckResult }) {
  const chip = result ? VERDICT_CHIP[result.verdict] : undefined
  if (!result || !chip) return null
  return (
    <span
      title={result.reason}
      className="shrink-0 rounded-full px-2 py-0.5 text-[10px] font-medium"
      style={
        chip.tone === 'accent'
          ? { backgroundColor: 'var(--mrd-accent-soft)', color: 'var(--mrd-accent)' }
          : { backgroundColor: 'var(--mrd-bg-subtle)', color: 'var(--mrd-text-tertiary)' }
      }
    >
      {chip.label}
    </span>
  )
}

function Checkbox({ checked, onChange }: { checked: boolean; onChange: () => void }) {
  return (
    <input
      type="checkbox"
      checked={checked}
      onChange={onChange}
      className="h-4 w-4 shrink-0 cursor-pointer accent-[var(--mrd-accent)]"
    />
  )
}

function ErrorLine({ text }: { text: string }) {
  return (
    <p
      className="rounded-xl px-3 py-2 text-xs font-medium"
      style={{ backgroundColor: 'var(--mrd-danger-soft)', color: 'var(--mrd-danger)' }}
    >
      {text}
    </p>
  )
}
