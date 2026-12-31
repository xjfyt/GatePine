import type { Config, GatewayMetrics, Listener, LogEntry, Route } from '../../types'
import type { Site } from './resources'

export interface CertificateInfo {
  id: string
  names: string[]
  status: 'valid' | 'expiring' | 'expired' | 'pending' | 'unavailable'
  daysLeft: number
  revision?: number
}

export function siteResources(routes: Route[], config: Config, withDeployments = true) {
  const ids = new Set(routes.map(r => r.id))
  const services = new Set<string>()
  const policies = new Set<string>()
  const folders = new Set<string>()
  for (const r of routes) {
    if (r.serviceId) services.add(r.serviceId)
    if (r.canaryServiceId) services.add(r.canaryServiceId)
    if (r.aggregate) for (const source of r.aggregate.sources) services.add(source.serviceId)
    if (r.mount) folders.add(r.mount)
    for (const id of r.policyIds) policies.add(id)
  }
  const targets = withDeployments ? config.aiTargets?.filter(t => ids.has(t.routeId)) ?? [] : []
  for (const t of targets) services.add(t.serviceId)
  return { ids, services, policies, folders, targets }
}

export function siteReadings(
  site: Site, published: Config, revision: number, metrics: GatewayMetrics, failed: (row: LogEntry) => boolean,
) {
  if (!revision || revision !== metrics.revision || metrics.ready === false) return
  const { ids, services } = siteResources(site.routes, published)
  const logs = metrics.logs.filter(row => row.revision === revision && ids.has(row.route))
  const failures = logs.filter(failed)
  const nodes = metrics.health.filter(row => services.has(row.service))
  return {
    count: logs.length,
    errors: failures.length,
    latestError: failures[0],
    slowestMs: logs.length ? Math.max(...logs.map(row => row.durationMs)) : null,
    nodes,
    serving: nodes.filter(n => n.healthy && !n.drain).length,
    limits: (metrics.serviceLimits ?? []).filter(row => services.has(row.service) && row.maxInFlight),
  }
}

export interface Coverage {
  state: 'http' | 'unknown' | 'miss' | 'matched' | 'invalid'
  text: string
}

// Only the public names of the files from this exact published revision
// are useful. A replacement may reuse its ID while changing the whole chain.
export function siteCoverage(
  host: string, listener: Listener, config: Config, published: Config | undefined,
  revision: number, info: CertificateInfo[] | undefined,
): Coverage {
  if (listener.protocol !== 'https') return { state: 'http', text: 'HTTP 入口' }
  const unknown: Coverage = { state: 'unknown', text: '证书覆盖待确认' }
  if (!host || !published || !revision || !info) return unknown
  if (host === '*') return { ...unknown, text: '默认域名规则，请按实际主机核对证书' }
  const name = host.toLowerCase().replace(/^\[|\]$/g, '')
  if ((name.includes(':') || /^[\d.]+$/.test(name)) && listener.certificateIds.length !== 1)
    return { state: 'miss', text: 'IP 入口需要单独绑定一张证书' }
  const active = new Map(published.certificates.map(c => [c.id, c]))
  const draft = new Map(config.certificates.map(c => [c.id, c]))
  const rows = new Map(info.map(row => [row.id, row]))
  let exact: CertificateInfo | undefined
  let wildcard: CertificateInfo | undefined
  const dot = name.indexOf('.')
  const pattern = dot > 0 && !name.startsWith('*.') ? '*' + name.slice(dot) : undefined
  for (const id of listener.certificateIds) {
    const previous = active.get(id), candidate = draft.get(id), row = rows.get(id)
    if (!previous || !candidate || previous.certFile !== candidate.certFile ||
        previous.keyFile !== candidate.keyFile || row?.revision !== revision || row.status === 'unavailable')
      return unknown
    for (const entry of row.names) {
      const san = entry.toLowerCase()
      if (san === name) {
        if (exact) return unknown
        exact = row
      } else if (san === pattern) {
        if (wildcard) return unknown
        wildcard = row
      }
    }
  }
  const cert = exact ?? wildcard
  if (!cert) return { state: 'miss', text: '入口证书未覆盖此域名' }
  if (cert.status === 'expired') return { state: 'invalid', text: cert.id + ' 已过期' }
  if (cert.status === 'pending') return { state: 'invalid', text: cert.id + ' 尚未生效' }
  const term = cert.daysLeft === 0 ? '不足 1 天' : '剩余 ' + cert.daysLeft + ' 天'
  return { state: 'matched', text: cert.id + ' · 名称匹配 · ' + term }
}
