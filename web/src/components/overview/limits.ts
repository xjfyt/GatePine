import type { ConsumerMetrics, ServiceLimit } from '../../types'

export type LimitRow = {
  id:string
  policy?:string
  used:number
  limit:number
  rejected:number
  requests?:number
  idleMs?:number
  timeouts?:number
  caller?:ConsumerMetrics
}

type Gauge = { name:string; used:number; limit:number }

export function utilization({used,limit}:Pick<Gauge,'used'|'limit'>) {
  return limit > 0 ? used / limit : 0
}

export function gauges(row:LimitRow):Gauge[] {
  const c = row.caller
  const items = [{name:c ? '请求' : '', used:row.used, limit:row.limit}]
  if (c?.active != null && c.maxConcurrency != null) {
    items.push({name:'并发',used:c.active,limit:c.maxConcurrency})
  }
  if (c?.windowTokens != null && c.tpm != null && (c.tpm || c.windowTokens || c.tokenRejected || c.lateUsage)) {
    items.push({name:'Token',used:c.windowTokens,limit:c.tpm})
  }
  return items
}

function pressure(row:LimitRow) {
  const c = row.caller
  return Math.max(utilization(row),
    c?.maxConcurrency && c.active != null ? c.active / c.maxConcurrency : 0,
    c?.tpm && c.windowTokens != null ? c.windowTokens / c.tpm : 0)
}

export function serviceRows(values:readonly ServiceLimit[]):LimitRow[] {
  return values.filter(row => row.maxInFlight || row.responseIdleMs).map(row => ({
    id:row.service, used:row.inFlight, limit:row.maxInFlight, rejected:row.rejected,
    idleMs:row.responseIdleMs, timeouts:row.idleTimeouts,
  }))
}

export function callerRows(values:readonly ConsumerMetrics[]):LimitRow[] {
  return values.map(row => ({
    id:row.consumer, policy:row.policy, used:row.windowRequests, limit:row.rpm,
    rejected:row.rejected, requests:row.requests, caller:row,
  }))
}

// After a limit is reduced the real occupancy may exceed 100%. Keep the
// numbers intact. Only the visual track is clamped.
export function byPressure(rows:readonly LimitRow[], query:string) {
  const term = query.trim().toLowerCase()
  return rows.filter(row => !term || row.id.toLowerCase().includes(term) ||
    row.policy?.toLowerCase().includes(term))
    .sort((a,b) => pressure(b) - pressure(a) || b.rejected - a.rejected ||
      (b.timeouts ?? 0) - (a.timeouts ?? 0) || b.used - a.used)
}
