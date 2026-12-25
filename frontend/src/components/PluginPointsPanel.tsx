import { useQuery } from '@tanstack/react-query'
import { Button } from './Button'
import { ApiClientError, runPluginAction } from '../lib/api'
import { RefreshIcon } from './Icons'

interface PluginPoints {
  account: string | null
  balance: number | null
  /** Why the balance could not be read. */
  error: string | null
  /** Newest first; `at` in Unix seconds. */
  history: { at: number; title: string; points: number; balance: number | null }[]
  /** The site's own record. */
  url: string | null
}

export const pluginPointsKey = (instanceId: string) => ['plugins', 'points', instanceId]

const timeFormat = new Intl.DateTimeFormat('zh-CN', { month: '2-digit', day: '2-digit', hour: '2-digit', minute: '2-digit' })

/** Live points of the account a plugin is connected to, and what changed them. */
export function PluginPointsPanel({ instanceId, action, enabled }: { instanceId: string; action: string; enabled: boolean }) {
  const query = useQuery({
    queryKey: pluginPointsKey(instanceId),
    queryFn: async () => JSON.parse((await runPluginAction(instanceId, action)).message) as PluginPoints,
    enabled,
    staleTime: 0,
    retry: false,
  })
  const { data } = query
  const error = query.isError
    ? query.error instanceof ApiClientError
      ? query.error.detail
      : '积分读取失败'
    : data?.error

  if (!enabled) return <Note text="启用插件后可以查看积分" />
  if (query.isPending) return <Note text="读取中…" />

  return (
    <div className="space-y-4">
      <div className="flex items-end justify-between gap-3 rounded-2xl p-4" style={{ backgroundColor: 'var(--mrd-bg-subtle)' }}>
        <div className="min-w-0">
          <p className="truncate text-xs" style={{ color: 'var(--mrd-text-secondary)' }}>
            {data?.account || '当前积分'}
          </p>
          <p className="mt-1 text-3xl font-semibold tabular-nums">{data?.balance ?? '—'}</p>
          {error && (
            <p className="mt-1 text-xs wrap-anywhere" style={{ color: 'var(--mrd-text-secondary)' }}>
              {error}
            </p>
          )}
        </div>
        <Button
          variant="ghost"
          size="icon-sm"
          disabled={query.isFetching}
          onClick={() => void query.refetch()}
          aria-label="刷新积分"
          style={{ color: 'var(--mrd-accent)' }}
        >
          <RefreshIcon size={15} className={query.isFetching ? 'animate-spin' : undefined} />
        </Button>
      </div>

      {data && data.history.length > 0 ? (
        <ul className="divide-y rounded-2xl border" style={{ borderColor: 'var(--mrd-border-subtle)' }}>
          {data.history.map((e, i) => (
            <li key={`${e.at}-${i}`} className="flex items-center gap-3 px-3.5 py-2.5 text-xs" style={{ borderColor: 'var(--mrd-border-subtle)' }}>
              <div className="min-w-0 flex-1">
                <p className="truncate font-medium" title={e.title}>
                  {e.title}
                </p>
                <p className="mt-0.5 tabular-nums" style={{ color: 'var(--mrd-text-tertiary)' }}>
                  {timeFormat.format(e.at * 1000)}
                </p>
              </div>
              <div className="shrink-0 text-right tabular-nums">
                <p className="font-semibold" style={{ color: e.points > 0 ? 'var(--mrd-success)' : undefined }}>
                  {e.points > 0 ? `+${e.points}` : e.points}
                </p>
                {e.balance != null && (
                  <p className="mt-0.5" style={{ color: 'var(--mrd-text-tertiary)' }}>
                    余 {e.balance}
                  </p>
                )}
              </div>
            </li>
          ))}
        </ul>
      ) : (
        <Note text="还没有积分变动" />
      )}

      {data?.url && /^https:\/\//.test(data.url) && (
        <a href={data.url} target="_blank" rel="noreferrer" className="inline-block text-xs font-semibold underline-offset-2 hover:underline" style={{ color: 'var(--mrd-accent)' }}>
          站内完整记录 ↗
        </a>
      )}
    </div>
  )
}

function Note({ text }: { text: string }) {
  return (
    <p className="py-8 text-center text-xs" style={{ color: 'var(--mrd-text-secondary)' }}>
      {text}
    </p>
  )
}
