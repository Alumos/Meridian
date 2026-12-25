import { useEffect, useState } from 'react'
import QRCode from 'qrcode'

export function QrCodeSvg({ value, size = 188 }: { value: string; size?: number }) {
  const [svgMarkup, setSvgMarkup] = useState<string>('')

  useEffect(() => {
    let cancelled = false
    QRCode.toString(value, {
      type: 'svg',
      width: size,
      margin: 1,
      color: {
        dark: '#111827',
        light: '#ffffff',
      },
    })
      .then((svg) => {
        if (!cancelled) setSvgMarkup(svg)
      })
      .catch(() => {
        if (!cancelled) setSvgMarkup('')
      })
    return () => {
      cancelled = true
    }
  }, [value, size])

  if (!svgMarkup) {
    return (
      <div
        className="flex items-center justify-center rounded-2xl bg-white text-xs text-slate-500"
        style={{ width: size, height: size }}
      >
        正在生成二维码…
      </div>
    )
  }

  return (
    <div
      className="inline-flex items-center justify-center rounded-2xl bg-white p-2.5 shadow-md ring-1 ring-black/5"
      style={{ width: size + 20, height: size + 20 }}
      // Generated locally from the validated 115 QR URL without external trackers.
      dangerouslySetInnerHTML={{ __html: svgMarkup }}
    />
  )
}
