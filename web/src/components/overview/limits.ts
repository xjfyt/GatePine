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
}

export function utilization({used,limit}:LimitRow) {
  return limit > 0 ? used / limit : 0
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
    rejected:row.rejected, requests:row.requests,
  }))
}

// After a limit is reduced the real occupancy may exceed 100%. Keep the
// numbers intact. Only the visual track is clamped.
export function byPressure(rows:readonly LimitRow[], query:string) {
  const term = query.trim().toLowerCase()
  return rows.filter(row => !term || row.id.toLowerCase().includes(term) ||
    row.policy?.toLowerCase().includes(term))
    .sort((a,b) => utilization(b) - utilization(a) || b.rejected - a.rejected ||
      (b.timeouts ?? 0) - (a.timeouts ?? 0) || b.used - a.used)
}
