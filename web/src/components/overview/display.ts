import type { GatewayMetrics } from '../../types'

export type TrendKind = '请求量' | '流量' | '延迟'

const integer = new Intl.NumberFormat('zh-CN')
const decimal = new Intl.NumberFormat('zh-CN', { maximumFractionDigits: 2 })
const short = new Intl.NumberFormat('zh-CN', { notation: 'compact', maximumFractionDigits: 1 })
export const count = (n: number) => integer.format(n)
export const compact = (n: number) => short.format(n)
export const precise = (n?: number | null) => n == null ? '—' : n > 0 && n < .01 ? '< 0.01' : decimal.format(n)
export const percent = (n: number, total: number) => !total ? '—' : n < total && n / total >= .99995
  ? '> 99.99%' : precise(100 * n / total) + '%'

// Use the same population in the summary, minute series and histogram.
// A zero-length HTTP request is a sample. A minute of TCP only is a gap.
export function minuteLatency(point:GatewayMetrics['series'][number], http:boolean) {
  if (http) return point.httpSamples ? point.httpP95Ms ?? null : null
  return point.requests ? point.p95Ms ?? null : null
}

// Keep the small-response readout in ms. A long stream can finish
// hours later, so the tile scales the value without changing the graph.
export function tileLatency(ms:number, completed:number) {
  if (!completed) return {value:'—', unit:''}
  if (ms < 1000) return {value:precise(ms), unit:'ms'}
  const [value, unit] = sessionDuration(ms, completed).split(' ')
  return {value, unit}
}

export function sessionDuration(ms:number, completed:number) {
  if (!completed) return '—'
  if (ms >= 86400000) return precise(ms / 86400000) + ' 天'
  if (ms >= 3600000) return precise(ms / 3600000) + ' h'
  if (ms >= 60000) return precise(ms / 60000) + ' min'
  if (ms >= 1000) return precise(ms / 1000) + ' s'
  return ms > 0 && ms < 1 ? precise(ms * 1000) + ' μs' : precise(ms) + ' ms'
}

export function bytes(n: number) {
  const units = ['B', 'KiB', 'MiB', 'GiB', 'TiB', 'PiB', 'EiB']
  let i = 0
  while (n >= 1024 && i < units.length - 1) { n /= 1024; i++ }
  return decimal.format(n) + ' ' + units[i]
}

export function uptime(seconds: number) {
  if (seconds < 60) return seconds + ' 秒'
  if (seconds < 3600) return Math.floor(seconds / 60) + ' 分钟'
  if (seconds < 86400) return Math.floor(seconds / 3600) + ' 小时 ' + Math.floor(seconds / 60 % 60) + ' 分'
  return Math.floor(seconds / 86400) + ' 天 ' + Math.floor(seconds / 3600 % 24) + ' 小时'
}

// The gateway fills the hour with zeroes. Trim startup padding while keeping
// every real idle minute. For older servers estimate the current minute phase
// at receipt and preserve any earlier bucket containing observed traffic.
export function visibleSeries(m: GatewayMetrics, received = Date.now()) {
  const series = m.series
  if (!series.length) return series
  const startTime = Date.parse(m.startedAt ?? '')
  const lastTime = Date.parse(series.at(-1)!.time)
  const seconds = Math.floor((received % 60000) / 1000)
  const elapsed = Number.isFinite(startTime) && Number.isFinite(lastTime)
    ? Math.floor((lastTime - Math.floor(startTime / 60000) * 60000) / 60000)
    : Math.ceil((m.uptimeSeconds - seconds) / 60)
  const first = series.findIndex(p => p.requests || p.errors || p.bytesIn || p.bytesOut)
  const length = Math.max(1, 1 + elapsed, first < 0 ? 0 : series.length - first)
  return series.slice(-length)
}

// Coordinates are percentages. Keep curves within each pair of observations
// and break the series wherever a minute has no measured latency.
export function curves(values: (number | null)[], scale: number) {
  const segments: { path: string; start: number; end: number; y: number }[] = []
  const positions = values.map(n => n == null ? null : 100 - 100 * n / scale)
  // Harmonic mean tangents avoid overshoot and preserve monotonic runs.
  const slopes = positions.map((y, i) => {
    if (y == null) return 0
    const before = positions[i - 1], after = positions[i + 1]
    if (before == null) return (after ?? y) - y
    if (after == null) return y - before
    const a = y - before, b = after - y
    return a * b > 0 ? 2 * a * b / (a + b) : 0
  })
  let prev: typeof segments[number] | undefined
  positions.forEach((y, i) => {
    if (y === null) { prev = undefined; return }
    const x = values.length > 1 ? 100 * i / (values.length - 1) : 50
    if (!prev) {
      prev = { path: 'M' + x + ',' + y, start: x, end: x, y }
      segments.push(prev)
    } else {
      const dx = (x - prev.end) / 3
      const left = [prev.end + dx, prev.y + slopes[i - 1] / 3]
      const right = [x - dx, y - slopes[i] / 3]
      prev.path += ' C' + left + ' ' + right + ' ' + x + ',' + y
      prev.end = x
      prev.y = y
    }
  })
  return segments.map(({ path, start, end, y }) => ({
    line: path,
    area: path + ' L' + end + ',100 L' + start + ',100 Z',
    dot: start === end ? { left: start + '%', top: y + '%' } : null,
  }))
}
