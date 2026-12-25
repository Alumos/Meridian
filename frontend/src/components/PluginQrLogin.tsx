import { useEffect, useState } from 'react'
import { useMutation } from '@tanstack/react-query'
import { Button } from './Button'
import { QrCodeSvg } from './QrCodeSvg'
import { runPluginAction } from '../lib/api'
import { errorText as baseErrorText } from '../lib/format'

/** Actions of a plugin that signs in by QR code. */
export interface QrLoginSpec {
  /** Returns `{qr, ticket}` as JSON; `qr` is the text of the code, or a picture of it as a `data:image/` address. */
  start: string
  /** Called with `{ticket}`; returns `{status: 'waiting' | 'done' | 'expired', message?}` as JSON. */
  poll: string
  label?: string
}

const POLL_MS = 2_000
const GIVE_UP_MS = 3 * 60_000

const errorText = (err: unknown) => baseErrorText(err, '登录失败，请重试')

export function PluginQrLogin({
  instanceId,
  enabled,
  spec,
  onDone,
}: {
  instanceId: string
  enabled: boolean
  spec: QrLoginSpec
  onDone: () => void
}) {
  const [code, setCode] = useState<{ qr: string; ticket: string } | null>(null)
  const [note, setNote] = useState<{ ok: boolean; text: string } | null>(null)

  const start = useMutation({
    mutationFn: async () =>
      JSON.parse((await runPluginAction(instanceId, spec.start)).message) as { qr: string; ticket: string },
    onMutate: () => setNote(null),
    onSuccess: setCode,
    onError: (err) => setNote({ ok: false, text: errorText(err) }),
  })

  useEffect(() => {
    if (!code) return
    let stopped = false
    let timer = 0
    const startedAt = Date.now()
    const finish = (ok: boolean, text: string) => {
      setCode(null)
      setNote({ ok, text })
      if (ok) onDone()
    }
    const poll = async () => {
      try {
        const { message } = await runPluginAction(instanceId, spec.poll, { ticket: code.ticket })
        if (stopped) return
        const result = JSON.parse(message) as { status: string; message?: string }
        if (result.status === 'done') return finish(true, result.message ?? '登录成功')
        if (result.status === 'expired') return finish(false, result.message ?? '二维码已失效')
      } catch (err) {
        if (!stopped) finish(false, errorText(err))
        return
      }
      if (Date.now() - startedAt > GIVE_UP_MS) return finish(false, '二维码已失效')
      timer = window.setTimeout(() => void poll(), POLL_MS)
    }
    timer = window.setTimeout(() => void poll(), POLL_MS)
    return () => {
      stopped = true
      window.clearTimeout(timer)
    }
    // Only a new code starts polling anew.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [code])

  if (code) {
    return (
      <div className="flex flex-col items-center gap-3 py-2">
        {code.qr.startsWith('data:image/') ? (
          <img src={code.qr} alt="登录二维码" width={188} height={188} className="rounded-lg bg-white p-2" />
        ) : (
          <QrCodeSvg value={code.qr} size={188} />
        )}
        <Button onClick={() => setCode(null)}>取消</Button>
      </div>
    )
  }
  return (
    <div className="flex flex-wrap items-center gap-3">
      <Button
        variant="primary"
        disabled={!enabled || start.isPending}
        title={enabled ? undefined : '启用后可用'}
        onClick={() => start.mutate()}
      >
        {start.isPending ? '正在获取…' : (spec.label ?? '扫码登录')}
      </Button>
      {note && (
        <span
          role="status"
          className="text-xs font-medium"
          style={{ color: note.ok ? 'var(--mrd-success)' : 'var(--mrd-danger)' }}
        >
          {note.text}
        </span>
      )}
    </div>
  )
}
