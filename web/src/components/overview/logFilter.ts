import type { LogEntry, Route } from '../../types'

export type LogScope = {
  status?:string
  route?:string
  method?:string
  service?:string
  revision?:string
  withUpstream?:boolean
}
type Filters = LogScope & {
  query:string
  method:string
  status:string
  minimumMs:number
  slowestFirst:boolean
}

export function version(row:LogEntry) {
  return row.revision && Number.isSafeInteger(row.revision) && row.revision > 0 ? String(row.revision) : ''
}

export function hasUpstream(row:LogEntry) {
  return !!row.upstream && row.upstream !== '-'
}

type Branch = 'primary' | 'canary'
type Lane = { service:string; requests:number; errors:number }
export type Rollout = { route:string; planned:number; total:number; primary:Lane; canary:Lane }

// Configuration is a moving target. A service ID by itself does not prove a
// past request was a canary, especially if a route has since been rolled back.
export function branch(row:LogEntry, route:Route | undefined, revision:number):Branch | undefined {
  if (!version(row) || row.revision !== revision || !row.service || row.route !== route?.id ||
      route.action !== 'proxy' || !route.canaryServiceId || !route.canaryPercent) return
  if (row.service === route.canaryServiceId) return 'canary'
  if (row.service === route.serviceId) return 'primary'
}

export function rollouts(rows:readonly LogEntry[], routes:readonly Route[], revision:number) {
  const current = new Map(routes.filter(r => r.canaryServiceId).map(r => [r.id,r]))
  const result = new Map<string,Rollout>()
  const lane = (service:string) => ({service, requests:0, errors:0})
  for (const row of rows) {
    // ACL or policy denials can carry the service checked, without having
    // selected a destination. Only include entries with an upstream address.
    if (!hasUpstream(row)) continue
    const route = current.get(row.route)
    const side = branch(row, route, revision)
    if (!side || !route?.canaryServiceId || !route.canaryPercent) continue
    const group = result.get(row.route) ?? {
      route:row.route, planned:route.canaryPercent, total:0,
      primary:lane(route.serviceId), canary:lane(route.canaryServiceId),
    }
    group.total++
    group[side].requests++
    if (row.status >= 400) group[side].errors++
    result.set(row.route,group)
  }
  return [...result.values()].sort((a,b) => a.route.localeCompare(b.route))
}

// The notes are current configuration hints. Keep the original entries intact
// for export and retain the gateway's newest-first order for equal durations.
export function filterLogs(
  rows:readonly LogEntry[], notes:ReadonlyMap<string,string>, filters:Filters,
  services?:ReadonlyMap<string,string>, revision?:number,
) {
  const { method, status, minimumMs, slowestFirst, route, service } = filters
  const term = filters.query.trim().toLowerCase()
  const found = rows.filter(row => {
    if (method && row.method !== method) return false
    if (route && row.route !== route) return false
    if (service && row.service !== service) return false
    if (filters.revision && (version(row) || '0') !== filters.revision) return false
    if (filters.withUpstream && !hasUpstream(row)) return false
    if (row.durationMs < minimumMs) return false
    if (status === 'error' && row.status < 400) return false
    if (status !== 'all' && status !== 'error' && Math.floor(row.status / 100) !== Number(status)) return false
    if (!term) return true
    const showNote = !row.revision || !revision || row.revision === revision
    return [row.route, row.upstream, row.method, String(row.status), row.service ?? '',
      version(row) ? 'v' + version(row) : '', showNote ? notes.get(row.route) : '',
      showNote && row.service ? services?.get(row.service) : '']
      .some(field => field?.toLowerCase().includes(term))
  })
  return slowestFirst ? found.sort((a,b) => b.durationMs - a.durationMs) : found
}
