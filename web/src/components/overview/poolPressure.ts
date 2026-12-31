import type { GatewayMetrics } from '../../types'

type Snapshot = Pick<GatewayMetrics, 'startedAt'|'uptimeSeconds'|'upstreamPools'>
type Pools = NonNullable<Snapshot['upstreamPools']>
export type PoolSample = Pick<Pools, 'created'|'evicted'> & { start?:string; time:number }

// Count server seconds, not wall time since mounting. Navigating back to the
// overview can first deliver a snapshot from an earlier refresh.
export function samplePools(history:readonly PoolSample[], m:Snapshot):PoolSample[] {
  const { upstreamPools:p, startedAt:start, uptimeSeconds:time } = m
  if (!p || ![time,p.created,p.evicted].every(n => Number.isSafeInteger(n) && n >= 0)) return []
  const sample = { start, time, created:p.created, evicted:p.evicted }
  const last = history.at(-1)
  if (!last || start !== last.start || time < last.time || p.created < last.created || p.evicted < last.evicted) {
    return [sample]
  }
  return [...history.filter(row => row.time >= time - 300 && row.time < time).slice(-63), sample]
}

export function poolWindow(samples:readonly PoolSample[]) {
  if (samples.length < 2) return
  const first = samples[0]
  const last = samples[samples.length-1]
  const elapsed = last.time - first.time
  if (elapsed <= 0) return
  const created = last.created - first.created
  const evicted = last.evicted - first.evicted
  // Width represents actual time. Height is normalized to the peak interval
  // rate. A flat zero series never renders a spurious event.
  const intervals = samples.slice(1).map((row,i) => {
    const prev = samples[i]
    const seconds = row.time - prev.time
    return {
      x:100 * (prev.time - first.time) / elapsed, width:100 * seconds / elapsed,
      rate:60 * (row.evicted - prev.evicted) / seconds,
    }
  })
  const peak = Math.max(...intervals.map(row => row.rate))
  const bars = intervals.filter(row => row.rate > 0).map(row => ({
    ...row, height:100 * row.rate / peak,
  }))
  return { elapsed, created, evicted, rate:60 * evicted / elapsed, peak, bars }
}

type Health = GatewayMetrics['health'][number]
export function nodeSummary(nodes:readonly Health[]) {
  const serving:Health[] = [], draining:Health[] = [], excluded:Health[] = []
  for (const node of nodes) {
    if (node.drain) draining.push(node)
    else if (!node.healthy) excluded.push(node)
    else serving.push(node)
  }
  return {
    rows:[...excluded, ...draining, ...serving],
    serving:serving.length, draining:draining.length, excluded:excluded.length,
  }
}
