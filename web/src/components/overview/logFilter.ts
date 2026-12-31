import type { LogEntry } from '../../types'

type Filters = {
  query: string
  method: string
  status: string
  minimumMs: number
  slowestFirst: boolean
}

// The notes are current configuration hints. Keep the original entries intact
// for export and retain the gateway's newest-first order for equal durations.
export function filterLogs(rows: readonly LogEntry[], notes: ReadonlyMap<string, string>, filters: Filters) {
  const { method, status, minimumMs, slowestFirst } = filters
  const term = filters.query.trim().toLowerCase()
  const found = rows.filter(row => {
    if (method && row.method !== method) return false
    if (row.durationMs < minimumMs) return false
    if (status === 'error' && row.status < 400) return false
    if (status !== 'all' && status !== 'error' && Math.floor(row.status / 100) !== Number(status)) return false
    return !term || [row.route, row.upstream, row.method, String(row.status), notes.get(row.route) ?? '']
      .some(field => field.toLowerCase().includes(term))
  })
  return slowestFirst ? found.sort((a, b) => b.durationMs - a.durationMs) : found
}
