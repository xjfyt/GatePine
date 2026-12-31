import type { GatewayMetrics } from '../../types'

interface Sample {
  time: number
  rss: number
  cpu: number | null
  connections: number | null
}

export function record(previous: Sample[], m: GatewayMetrics, time: number) {
  const history = previous.filter(p => p.time > time - 300000 && p.time < time).slice(-63)
  const connections = m.connections?.limit ? 100 * m.connections.active / m.connections.limit : null
  return [...history, {time, rss: m.rssBytes, cpu: m.cpuPercent ?? null, connections}]
}

// Use actual time spacing. Never bridge an unavailable CPU or memory reading.
export function trace(history: Sample[], field: keyof Omit<Sample, 'time'>) {
  let missing = history.length - 1
  while (missing >= 0 && history[missing][field] != null && (field !== 'rss' || history[missing].rss)) missing--
  const samples = history.slice(missing + 1)
  if (samples.length < 2) return null
  const elapsed = samples.at(-1)!.time - samples[0].time
  if (elapsed < 1000) return null
  const peak = Math.max(...samples.map(p => p[field]!))
  const points = samples.map(p => {
    const x = 100 * (p.time - samples[0].time) / elapsed
    // Leave a little padding above the peak, keeping the baseline at zero.
    const y = 96 - 88 * p[field]! / Math.max(1, peak)
    return x + ',' + y
  }).join(' ')
  return { points, seconds: Math.round(elapsed / 1000), peak }
}
