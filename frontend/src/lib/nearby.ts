/** Quicker than this, the server is on the same local network, or as good as. */
const NEAR_MS = 5
const SAMPLES = 8
const TTL_MS = 5 * 60_000

let last: { at: number; ms: Promise<number> } | null = null

async function ping() {
  const started = performance.now()
  const response = await fetch('/healthz', { cache: 'no-store', signal: AbortSignal.timeout(2000) })
  await response.arrayBuffer()
  return performance.now() - started
}

async function measure() {
  try {
    // The first request may have to open the connection.
    await ping()
    let best = Infinity
    for (let i = 0; i < SAMPLES && best >= NEAR_MS; i += 1) {
      best = Math.min(best, await ping())
      // Far away: more samples will not change that.
      if (i >= 2 && best > NEAR_MS * 5) break
    }
    return best
  } catch {
    return Infinity
  }
}

/** Shortest round trip to the server in milliseconds. */
export function roundTrip() {
  if (!last || Date.now() - last.at > TTL_MS) last = { at: Date.now(), ms: measure() }
  return last.ms
}

export function isNear(ms: number) {
  return ms < NEAR_MS
}
