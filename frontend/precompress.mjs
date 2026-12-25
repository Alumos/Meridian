import { readdirSync, readFileSync, statSync, writeFileSync } from 'node:fs'
import { extname, join } from 'node:path'
import { brotliCompressSync, constants, gzipSync } from 'node:zlib'

const DIST_DIR = join(import.meta.dirname, 'dist')
const MIN_BYTES = 1024
const COMPRESSIBLE_EXTS = new Set([
  '.js',
  '.mjs',
  '.css',
  '.html',
  '.svg',
  '.json',
])

function walk(dir) {
  const files = []
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const full = join(dir, entry.name)
    if (entry.isDirectory()) {
      files.push(...walk(full))
    } else if (entry.isFile()) {
      files.push(full)
    }
  }
  return files
}

let count = 0
let rawTotal = 0
let brTotal = 0
let gzTotal = 0

for (const file of walk(DIST_DIR)) {
  if (!COMPRESSIBLE_EXTS.has(extname(file).toLowerCase())) {
    continue
  }
  const size = statSync(file).size
  if (size < MIN_BYTES) {
    continue
  }

  const raw = readFileSync(file)
  const br = brotliCompressSync(raw, {
    params: {
      [constants.BROTLI_PARAM_QUALITY]: 11,
      [constants.BROTLI_PARAM_MODE]: constants.BROTLI_MODE_TEXT,
      [constants.BROTLI_PARAM_SIZE_HINT]: raw.length,
    },
  })
  const gz = gzipSync(raw, { level: 9 })

  let emitted = false
  if (br.length < raw.length) {
    writeFileSync(`${file}.br`, br)
    brTotal += br.length
    emitted = true
  }
  if (gz.length < raw.length) {
    writeFileSync(`${file}.gz`, gz)
    gzTotal += gz.length
    emitted = true
  }
  if (emitted) {
    count += 1
    rawTotal += raw.length
  }
}

if (count > 0) {
  const kb = (n) => `${(n / 1024).toFixed(1)} KiB`
  console.log(
    `precompress: ${count} assets | raw ${kb(rawTotal)} -> br ${kb(brTotal)}, gz ${kb(gzTotal)}`,
  )
}
