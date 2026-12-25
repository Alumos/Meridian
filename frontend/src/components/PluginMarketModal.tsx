import { useState } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Button } from './Button'
import { Dialog } from './Dialog'
import { LinkIcon, PlusIcon, PuzzleIcon, RefreshIcon, TrashIcon } from './Icons'
import { errorText } from '../lib/format'
import {
  activeBadgesKey,
  activeThemeKey,
  addPluginRepository,
  deletePluginRepository,
  fetchPluginMarket,
  installMarketPlugin,
  syncPluginRepositories,
  type MarketPlugin,
  type PluginMarketResponse,
} from '../lib/api'

/** `owner/repo` for GitHub index URLs, the host otherwise. */
function repoLabel(indexUrl: string) {
  try {
    const url = new URL(indexUrl)
    if (url.hostname === 'raw.githubusercontent.com') {
      const [owner, repo] = url.pathname.split('/').filter(Boolean)
      return `${owner}/${repo}`
    }
    return url.host
  } catch {
    return indexUrl
  }
}

function permissionLines(p: MarketPlugin): string[] {
  const perms = p.permissions ?? {}
  const lines: string[] = []
  if (p.capabilities.includes('theme')) lines.push('自定义 Meridian 全局外观主题')
  const library = perms.library ?? []
  if (library.includes('cover')) lines.push('读取媒体库的海报与剧照，并更换媒体库封面')
  else if (library.includes('read')) lines.push('读取媒体库的片名、海报与剧照')
  if ((perms.http_domains ?? []).length > 0) lines.push(`访问 ${perms.http_domains!.join('、')}`)
  if ((perms.config_domains ?? []).length > 0) lines.push('访问你在设置里填写的地址')
  if ((perms.secrets ?? []).length > 0) lines.push('加密保存你填写的密钥')
  if (lines.length === 0) lines.push('不联网，不读取媒体库')
  return lines
}

export function PluginMarketModal({ onClose }: { onClose: () => void }) {
  const queryClient = useQueryClient()
  const [repoInput, setRepoInput] = useState('')
  const [error, setError] = useState<string | null>(null)
  const [confirming, setConfirming] = useState<string | null>(null)
  const [done, setDone] = useState<Record<string, string>>({})

  const marketQuery = useQuery({ queryKey: ['plugin-market'], queryFn: fetchPluginMarket })
  const setMarket = (data: PluginMarketResponse) => queryClient.setQueryData(['plugin-market'], data)

  const syncMutation = useMutation({
    mutationFn: syncPluginRepositories,
    onMutate: () => setError(null),
    onSuccess: setMarket,
    onError: (err) => setError(errorText(err, '刷新失败')),
  })
  const addMutation = useMutation({
    mutationFn: () => addPluginRepository(repoInput.trim()),
    onMutate: () => setError(null),
    onSuccess: (data) => {
      setMarket(data)
      setRepoInput('')
    },
    onError: (err) => setError(errorText(err, '添加仓库失败')),
  })
  const removeMutation = useMutation({
    mutationFn: deletePluginRepository,
    onMutate: () => setError(null),
    onSuccess: setMarket,
    onError: (err) => setError(errorText(err, '移除仓库失败')),
  })
  const installMutation = useMutation({
    mutationFn: (p: MarketPlugin) => installMarketPlugin(p.repository_id, p.id),
    onMutate: () => setError(null),
    onSuccess: (res, p) => {
      setConfirming(null)
      setDone((prev) => ({ ...prev, [`${p.repository_id}:${p.id}`]: res.message }))
      void queryClient.invalidateQueries({ queryKey: ['plugin-market'] })
      void queryClient.invalidateQueries({ queryKey: ['plugins'] })
      void queryClient.invalidateQueries({ queryKey: activeThemeKey })
      void queryClient.invalidateQueries({ queryKey: activeBadgesKey })
    },
    onError: (err, p) => setError(errorText(err, p.update_available ? '更新失败' : '安装失败')),
  })

  const repositories = marketQuery.data?.repositories ?? []
  const plugins = marketQuery.data?.plugins ?? []

  return (
    <Dialog
      onClose={onClose}
      title="插件仓库"
      width="lg"
      actions={
        <Button
          variant="ghost"
          size="icon-sm"
          onClick={() => syncMutation.mutate()}
          disabled={syncMutation.isPending}
          aria-label="刷新仓库"
        >
          <RefreshIcon size={16} className={syncMutation.isPending ? 'animate-spin' : ''} />
        </Button>
      }
    >
      <div className="space-y-6">
        <section className="space-y-2">
          <form
            className="flex gap-2"
            onSubmit={(e) => {
              e.preventDefault()
              if (repoInput.trim()) addMutation.mutate()
            }}
          >
            <input
              value={repoInput}
              onChange={(e) => setRepoInput(e.target.value)}
              placeholder="GitHub 仓库，如 owner/repo"
              aria-label="GitHub 仓库"
              className="mrd-input flex-1"
            />
            <Button type="submit" variant="primary" disabled={!repoInput.trim() || addMutation.isPending}>
              <PlusIcon size={13} />
              <span>{addMutation.isPending ? '读取中…' : '添加'}</span>
            </Button>
          </form>
          <ul className="space-y-1.5">
            {repositories.map((repo) => (
              <li
                key={repo.id}
                className="flex items-center gap-3 rounded-2xl px-3.5 py-2.5 text-xs"
                style={{ backgroundColor: 'var(--mrd-bg-subtle)' }}
              >
                <LinkIcon size={14} style={{ color: 'var(--mrd-text-tertiary)' }} />
                <div className="min-w-0 flex-1">
                  <div className="truncate font-medium">{repo.name}</div>
                  <div className="truncate" style={{ color: 'var(--mrd-text-tertiary)' }}>
                    {repo.last_error && !repo.last_synced_at ? (
                      <span style={{ color: 'var(--mrd-warning)' }}>{repo.last_error}</span>
                    ) : (
                      `${repoLabel(repo.index_url)} · ${repo.plugin_count} 个插件`
                    )}
                  </div>
                </div>
                {!repo.is_official && (
                  <Button
                    variant="ghost"
                    size="icon-sm"
                    onClick={() => removeMutation.mutate(repo.id)}
                    disabled={removeMutation.isPending}
                    aria-label={`移除 ${repo.name}`}
                  >
                    <TrashIcon size={13} />
                  </Button>
                )}
              </li>
            ))}
          </ul>
        </section>

        {error && (
          <p
            className="rounded-xl px-3 py-2 text-xs font-medium"
            style={{ backgroundColor: 'var(--mrd-danger-soft)', color: 'var(--mrd-danger)' }}
          >
            {error}
          </p>
        )}

        <section className="grid gap-3 sm:grid-cols-2">
          {marketQuery.isLoading
            ? [0, 1].map((n) => <div key={n} className="mrd-surface h-[120px] animate-pulse rounded-[20px]" />)
            : plugins.map((p) => {
                const key = `${p.repository_id}:${p.id}`
                return (
                  <MarketCard
                    key={key}
                    plugin={p}
                    note={done[key]}
                    confirming={confirming === key}
                    busy={installMutation.isPending && installMutation.variables?.id === p.id}
                    onInstall={() => (confirming === key ? installMutation.mutate(p) : setConfirming(key))}
                    onCancel={() => setConfirming(null)}
                  />
                )
              })}
        </section>
      </div>
    </Dialog>
  )
}

function MarketCard({
  plugin,
  note,
  confirming,
  busy,
  onInstall,
  onCancel,
}: {
  plugin: MarketPlugin
  note?: string
  confirming: boolean
  busy: boolean
  onInstall: () => void
  onCancel: () => void
}) {
  const installed = plugin.installed_version !== null
  const actionable = !plugin.incompatible && (!installed || plugin.update_available)
  const label = busy
    ? (plugin.update_available ? '更新中…' : '安装中…')
    : confirming
      ? (plugin.update_available ? '确认更新' : '确认安装')
      : plugin.update_available
        ? `更新到 ${plugin.version}`
        : installed
          ? '已安装'
          : '安装'

  const version = plugin.update_available && plugin.installed_version
    ? `当前 ${plugin.installed_version} → ${plugin.version}`
    : plugin.version

  return (
    <article className="mrd-surface flex flex-col gap-3 rounded-[20px] p-4">
      <div className="flex items-start gap-3">
        <div
          className="flex h-10 w-10 shrink-0 items-center justify-center rounded-2xl"
          style={{ backgroundColor: 'var(--mrd-accent-soft)', color: 'var(--mrd-accent)' }}
        >
          <PuzzleIcon size={18} />
        </div>
        <div className="min-w-0 flex-1">
          <h3 className="truncate text-sm font-semibold">
            {plugin.homepage ? (
              <a href={plugin.homepage} target="_blank" rel="noreferrer" className="hover:underline">
                {plugin.name}
              </a>
            ) : (
              plugin.name
            )}
          </h3>
          <p className="truncate text-[11px]" style={{ color: 'var(--mrd-text-tertiary)' }}>
            {[version, plugin.license, plugin.official_repository ? null : plugin.repository_name]
              .filter(Boolean)
              .join(' · ')}
          </p>
        </div>
      </div>
      <p className="line-clamp-2 text-xs leading-relaxed" style={{ color: 'var(--mrd-text-secondary)' }}>
        {plugin.description}
      </p>
      {confirming && (
        <ul className="space-y-1 rounded-xl p-3 text-xs" style={{ backgroundColor: 'var(--mrd-bg-subtle)' }}>
          {plugin.update_available && (
            <li className="font-medium" style={{ color: 'var(--mrd-accent)' }}>更新会保留现有设置、密钥与自动任务计划</li>
          )}
          {permissionLines(plugin).map((line) => (
            <li key={line}>{line}</li>
          ))}
        </ul>
      )}
      <div className="mt-auto flex items-center gap-2">
        <Button
          variant={actionable ? 'primary' : 'soft'}
          disabled={!actionable || busy}
          title={plugin.incompatible ?? undefined}
          onClick={onInstall}
        >
          {label}
        </Button>
        {confirming && !busy && <Button onClick={onCancel}>取消</Button>}
        {plugin.incompatible && (
          <span className="text-xs" style={{ color: 'var(--mrd-warning)' }}>
            {plugin.incompatible}
          </span>
        )}
        {note && !confirming && (
          <span className="text-xs font-medium" style={{ color: 'var(--mrd-success)' }}>
            {note}
          </span>
        )}
      </div>
    </article>
  )
}
