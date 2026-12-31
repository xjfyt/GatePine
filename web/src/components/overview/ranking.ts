import type { Config, GatewayMetrics, LlmCounters } from '../../types'

export const dimensions = { services: '服务', apis: '接口', routes: '路由' } as const
export const measures = {
  requests: '请求量', errors: '错误数', errorRate: '错误率', transfer: '总流量',
  bytesIn: '入站', bytesOut: '出站', p95Ms: 'P95',
} as const
export type Dimension = keyof typeof dimensions
export type Measure = keyof typeof measures

export function label(id: string) {
  if (id === '<other>') return '其他（合并）'
  if (id === '<unmatched>') return '未匹配路由'
  return id
}

// Join current notes by stable ID only. In particular never attribute historical
// requests to a different service after a route has been republished.
export function ranked(metrics: GatewayMetrics, published: Config, dimension: Dimension, sort: Measure) {
  const objects = dimension === 'services' ? published.services : published.routes
  const notes = new Map(objects.map(row => [row.id, row.note?.trim()]))
  return (metrics[dimension] ?? []).map(row => {
    const id = 'route' in row ? row.route : row.id
    const method = 'method' in row && row.method !== '*' ? row.method : ''
    return {
      id, method, note: notes.get(id), requests: row.requests, errors: row.errors,
      errorRate: row.requests ? row.errors / row.requests : null,
      transfer: row.bytesIn + row.bytesOut, bytesIn: row.bytesIn, bytesOut: row.bytesOut,
      p95Ms: 'p95Ms' in row && row.requests ? row.p95Ms : null,
    }
  }).sort((a, b) => (b[sort] ?? -1) - (a[sort] ?? -1) || b.requests - a.requests ||
    a.id.localeCompare(b.id) || a.method.localeCompare(b.method))
}

export function totalTokens(value: LlmCounters) {
  return value.usageSamples ? value.inputTokens + value.outputTokens : null
}
