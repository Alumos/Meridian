/**
 * Pure-TypeScript Evan Wallace ThumbHash decoder to inline PNG Data URL.
 * Zero external dependencies and zero DOM canvas usage — executes synchronously on frame 0.
 */

const CACHE_LIMIT = 512
const dataUrlCache = new Map<string, string>()

const CRC_TABLE = (() => {
  const table = new Uint32Array(256)
  for (let i = 0; i < 256; i++) {
    let c = i
    for (let k = 0; k < 8; k++) {
      c = (c & 1) !== 0 ? 0xedb88320 ^ (c >>> 1) : c >>> 1
    }
    table[i] = c >>> 0
  }
  return table
})()

function crc32(bytes: Uint8Array, start: number, end: number): number {
  let c = 0xffffffff
  for (let i = start; i < end; i++) {
    c = CRC_TABLE[(c ^ bytes[i]) & 0xff] ^ (c >>> 8)
  }
  return (c ^ 0xffffffff) >>> 0
}

function writeU32BE(buf: Uint8Array, offset: number, val: number): void {
  buf[offset] = (val >>> 24) & 0xff
  buf[offset + 1] = (val >>> 16) & 0xff
  buf[offset + 2] = (val >>> 8) & 0xff
  buf[offset + 3] = val & 0xff
}

export function thumbHashToRGBA(hash: Uint8Array): {
  w: number
  h: number
  rgba: Uint8Array
} {
  if (hash.length < 5) {
    throw new Error('ThumbHash too short')
  }

  const { PI, cos, round, max, min } = Math
  const header24 = hash[0] | (hash[1] << 8) | (hash[2] << 16)
  const header16 = hash[3] | (hash[4] << 8)

  const lDc = (header24 & 63) / 63
  const pDc = ((header24 >> 6) & 63) / 31.5 - 1
  const qDc = ((header24 >> 12) & 63) / 31.5 - 1
  const lScale = ((header24 >> 18) & 31) / 31
  const hasAlpha = (header24 >> 23) !== 0

  const pScale = ((header16 >> 3) & 63) / 63
  const qScale = ((header16 >> 9) & 63) / 63
  const isLandscape = (header16 >> 15) !== 0
  const lMax = hasAlpha ? 5 : 7
  const shortAxis = max(1, header16 & 7)
  const lxRaw = isLandscape ? lMax : shortAxis
  const lyRaw = isLandscape ? shortAxis : lMax
  const lx = max(3, lxRaw)
  const ly = max(3, lyRaw)

  if (hasAlpha && hash.length < 6) {
    throw new Error('ThumbHash alpha header truncated')
  }
  const aDc = hasAlpha ? (hash[5] & 15) / 15 : 1
  const aScale = hasAlpha ? (hash[5] >> 4) / 15 : 1

  const acStart = hasAlpha ? 6 : 5
  let acIndex = 0
  const decodeChannel = (nx: number, ny: number, scale: number): number[] => {
    const ac: number[] = []
    for (let cy = 0; cy < ny; cy++) {
      for (let cx = cy > 0 ? 0 : 1; cx * ny < nx * (ny - cy); cx++) {
        const byteIdx = acStart + (acIndex >> 1)
        const byteVal = byteIdx < hash.length ? hash[byteIdx] : 0
        const nibble = (byteVal >> ((acIndex & 1) * 4)) & 15
        ac.push((nibble / 7.5 - 1) * scale)
        acIndex += 1
      }
    }
    return ac
  }

  const lAc = decodeChannel(lx, ly, lScale)
  const pAc = decodeChannel(3, 3, pScale)
  const qAc = decodeChannel(3, 3, qScale)
  const aAc = hasAlpha ? decodeChannel(5, 5, aScale) : []

  const ratio = lxRaw / lyRaw
  const w = max(1, round(ratio > 1 ? 32 : 32 * ratio))
  const h = max(1, round(ratio > 1 ? 32 / ratio : 32))
  const rgba = new Uint8Array(w * h * 4)
  const fx = new Float32Array(7)
  const fy = new Float32Array(7)

  const maxFy = max(ly, hasAlpha ? 5 : 3)
  const maxFx = max(lx, hasAlpha ? 5 : 3)

  for (let y = 0, out = 0; y < h; y++) {
    for (let cy = 0; cy < maxFy; cy++) {
      fy[cy] = cos((PI / h) * (y + 0.5) * cy)
    }
    for (let x = 0; x < w; x++, out += 4) {
      for (let cx = 0; cx < maxFx; cx++) {
        fx[cx] = cos((PI / w) * (x + 0.5) * cx)
      }

      let l = lDc
      for (let cy = 0, j = 0; cy < ly; cy++) {
        const fy2 = fy[cy] * 2
        for (let cx = cy > 0 ? 0 : 1; cx * ly < lx * (ly - cy); cx++, j++) {
          l += lAc[j] * fx[cx] * fy2
        }
      }

      let p = pDc
      let q = qDc
      for (let cy = 0, j = 0; cy < 3; cy++) {
        const fy2 = fy[cy] * 2
        for (let cx = cy > 0 ? 0 : 1; cx * 3 < 3 * (3 - cy); cx++, j++) {
          const f = fx[cx] * fy2
          p += pAc[j] * f
          q += qAc[j] * f
        }
      }

      let a = aDc
      if (hasAlpha) {
        for (let cy = 0, j = 0; cy < 5; cy++) {
          const fy2 = fy[cy] * 2
          for (let cx = cy > 0 ? 0 : 1; cx * 5 < 5 * (5 - cy); cx++, j++) {
            a += aAc[j] * fx[cx] * fy2
          }
        }
      }

      const b = l - (2 / 3) * p
      const r = (3 * l - b + q) * 0.5
      const g = r - q

      rgba[out] = max(0, min(255, round(r * 255)))
      rgba[out + 1] = max(0, min(255, round(g * 255)))
      rgba[out + 2] = max(0, min(255, round(b * 255)))
      rgba[out + 3] = max(0, min(255, round(a * 255)))
    }
  }

  return { w, h, rgba }
}

export function rgbaToDataURL(w: number, h: number, rgba: Uint8Array): string {
  const rowBytes = w * 4 + 1
  const idatRawLen = h * rowBytes
  // zlib header (2) + stored deflate header (5) + raw scanlines + adler32 (4)
  const idatDataLen = 2 + 5 + idatRawLen + 4
  // PNG sig (8) + IHDR chunk (25) + IDAT chunk (12 + idatDataLen) + IEND chunk (12)
  const png = new Uint8Array(8 + 25 + 12 + idatDataLen + 12)

  // Signature
  png.set([137, 80, 78, 71, 13, 10, 26, 10], 0)

  // IHDR chunk
  writeU32BE(png, 8, 13)
  png.set([73, 72, 68, 82], 12) // "IHDR"
  writeU32BE(png, 16, w)
  writeU32BE(png, 20, h)
  png[24] = 8 // bit depth
  png[25] = 6 // RGBA
  png[26] = 0 // compression
  png[27] = 0 // filter
  png[28] = 0 // interlace
  writeU32BE(png, 29, crc32(png, 12, 29))

  // IDAT chunk
  const idatStart = 33
  writeU32BE(png, idatStart, idatDataLen)
  png.set([73, 68, 65, 84], idatStart + 4) // "IDAT"
  const zStart = idatStart + 8
  png[zStart] = 0x78
  png[zStart + 1] = 0x01
  png[zStart + 2] = 0x01 // BFINAL=1, BTYPE=00 (stored)
  png[zStart + 3] = idatRawLen & 0xff
  png[zStart + 4] = (idatRawLen >>> 8) & 0xff
  const nlen = ~idatRawLen & 0xffff
  png[zStart + 5] = nlen & 0xff
  png[zStart + 6] = (nlen >>> 8) & 0xff

  let s1 = 1
  let s2 = 0
  let dst = zStart + 7
  for (let y = 0; y < h; y++) {
    png[dst++] = 0 // filter: None
    s1 = (s1 + 0) % 65521
    s2 = (s2 + s1) % 65521
    const srcStart = y * w * 4
    const srcEnd = srcStart + w * 4
    for (let src = srcStart; src < srcEnd; src++) {
      const byte = rgba[src]
      png[dst++] = byte
      s1 += byte
      if (s1 >= 65521) s1 -= 65521
      s2 += s1
      if (s2 >= 65521) s2 -= 65521
    }
  }
  writeU32BE(png, dst, ((s2 << 16) | s1) >>> 0)
  writeU32BE(png, dst + 4, crc32(png, idatStart + 4, dst + 4))

  // IEND chunk
  const iendStart = dst + 8
  writeU32BE(png, iendStart, 0)
  png.set([73, 69, 78, 68], iendStart + 4) // "IEND"
  writeU32BE(png, iendStart + 8, crc32(png, iendStart + 4, iendStart + 8))

  let binary = ''
  for (let i = 0; i < png.length; i++) {
    binary += String.fromCharCode(png[i])
  }
  return `data:image/png;base64,${btoa(binary)}`
}

export function thumbHashToDataURL(base64: string | null | undefined): string | null {
  if (!base64) return null
  const cached = dataUrlCache.get(base64)
  if (cached) return cached

  try {
    const binary = atob(base64)
    const bytes = new Uint8Array(binary.length)
    for (let i = 0; i < binary.length; i++) {
      bytes[i] = binary.charCodeAt(i)
    }
    const { w, h, rgba } = thumbHashToRGBA(bytes)
    const url = rgbaToDataURL(w, h, rgba)
    if (dataUrlCache.size >= CACHE_LIMIT) {
      const oldestKey = dataUrlCache.keys().next().value
      if (oldestKey !== undefined) {
        dataUrlCache.delete(oldestKey)
      }
    }
    dataUrlCache.set(base64, url)
    return url
  } catch {
    return null
  }
}
