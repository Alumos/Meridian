import { useEffect, useState } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { GlassSelect } from './GlassSelect'
import { Button } from './Button'
import { Dialog } from './Dialog'
import { fetchSkipRules, saveSkipRule, type SkipRule } from '../lib/api'

/** Formats milliseconds as `m:ss` (or `h:mm:ss`); empty for 0. */
function formatClock(ms: number): string {
  if (ms <= 0) return ''
  const total = Math.round(ms / 1000)
  const h = Math.floor(total / 3600)
  const m = Math.floor((total % 3600) / 60)
  const s = total % 60
  const ss = String(s).padStart(2, '0')
  return h > 0 ? `${h}:${String(m).padStart(2, '0')}:${ss}` : `${m}:${ss}`
}

/** Parses `h:mm:ss`, `m:ss` or plain seconds; `null` when malformed. */
function parseClock(raw: string): number | null {
  const text = raw.trim()
  if (!text) return 0
  const parts = text.split(/[:：]/).map((p) => p.trim())
  if (parts.length > 3 || parts.some((p) => !/^\d+(\.\d+)?$/.test(p))) return null
  const seconds = parts.reduce((acc, p) => acc * 60 + Number(p), 0)
  return Math.round(seconds * 1000)
}

const WHOLE_WORK = 'all'

export function SkipRulesModal({
  open,
  itemId,
  seasonNumbers,
  onClose,
}: {
  open: boolean
  itemId: string
  seasonNumbers: number[]
  onClose: () => void
}) {
  const queryClient = useQueryClient()
  const [scope, setScope] = useState(WHOLE_WORK)
  const [introStart, setIntroStart] = useState('')
  const [introEnd, setIntroEnd] = useState('')
  const [credits, setCredits] = useState('')
  const [error, setError] = useState<string | null>(null)

  const rulesQuery = useQuery({
    queryKey: ['cinema', 'skip-rules', itemId],
    queryFn: () => fetchSkipRules(itemId),
    enabled: open,
  })

  const seasonOf = (value: string) => (value === WHOLE_WORK ? null : Number(value))

  useEffect(() => {
    const season = seasonOf(scope)
    const rule: SkipRule | undefined = rulesQuery.data?.find((r) => r.season_number === season)
    setIntroStart(formatClock(rule?.intro_start_ms ?? 0))
    setIntroEnd(formatClock(rule?.intro_end_ms ?? 0))
    setCredits(formatClock(rule?.credits_ms ?? 0))
    setError(null)
  }, [scope, rulesQuery.data])

  const saveMutation = useMutation({
    mutationFn: (payload: { intro_start_ms: number; intro_end_ms: number; credits_ms: number }) =>
      saveSkipRule(itemId, { season_number: seasonOf(scope), ...payload }),
    onSuccess: (rules) => {
      queryClient.setQueryData(['cinema', 'skip-rules', itemId], rules)
      onClose()
    },
    onError: (err) => setError(err instanceof Error ? err.message : '保存失败'),
  })

  const submit = (clear: boolean) => {
    if (clear) {
      saveMutation.mutate({ intro_start_ms: 0, intro_end_ms: 0, credits_ms: 0 })
      return
    }
    const values = [parseClock(introStart), parseClock(introEnd), parseClock(credits)]
    if (values.some((v) => v === null)) {
      setError('时间格式示例：1:30 或 90')
      return
    }
    const [start, end, tail] = values as number[]
    if (end > 0 && end <= start) {
      setError('片头结束需晚于开始')
      return
    }
    saveMutation.mutate({ intro_start_ms: start, intro_end_ms: end, credits_ms: tail })
  }

  const scopeOptions = [
    { value: WHOLE_WORK, label: seasonNumbers.length > 0 ? '全剧' : '本片' },
    ...seasonNumbers.map((n) => ({ value: String(n), label: n === 0 ? '特别篇' : `第 ${n} 季` })),
  ]

  return (
    <Dialog
      open={open}
      onClose={onClose}
      title="片头片尾"
      width="sm"
      footer={
        <>
          <Button disabled={saveMutation.isPending} onClick={() => submit(true)}>
            清除
          </Button>
          <Button variant="primary" disabled={saveMutation.isPending} onClick={() => submit(false)}>
            保存
          </Button>
        </>
      }
    >
      <div className="space-y-4">
        {scopeOptions.length > 1 ? (
          <GlassSelect value={scope} onChange={setScope} options={scopeOptions} ariaLabel="适用范围" />
        ) : null}
        <div className="grid grid-cols-2 gap-3">
          <label className="flex flex-col gap-1 text-xs">
            片头开始
            <input className="mrd-input" inputMode="numeric" placeholder="0:00" value={introStart} onChange={(e) => setIntroStart(e.target.value)} />
          </label>
          <label className="flex flex-col gap-1 text-xs">
            片头结束
            <input className="mrd-input" inputMode="numeric" placeholder="1:30" value={introEnd} onChange={(e) => setIntroEnd(e.target.value)} />
          </label>
        </div>
        <label className="flex flex-col gap-1 text-xs">
          片尾时长
          <input className="mrd-input" inputMode="numeric" placeholder="2:00" value={credits} onChange={(e) => setCredits(e.target.value)} />
        </label>
        {error ? <p className="text-xs" style={{ color: 'var(--mrd-danger)' }}>{error}</p> : null}
      </div>
    </Dialog>
  )
}
