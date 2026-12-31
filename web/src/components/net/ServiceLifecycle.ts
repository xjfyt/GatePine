import type { Endpoint, GatewayMetrics, HostHeader, Service } from '../../types'

type HostSelection = {
  mode:'node' | 'preserve' | Exclude<HostHeader['mode'], 'requestAuthority'>
  keepDefaultPort:boolean
  value:string
}

export function hostSelection(service: Service): HostSelection {
  const mode = service.hostHeader?.mode
  return {
    mode:mode === 'requestAuthority' ? 'preserve' : mode ?? (service.preserveHost ? 'preserve' : 'node'),
    keepDefaultPort:mode === 'requestAuthority',
    value:service.hostHeader?.mode === 'fixed' ? service.hostHeader.value : '',
  }
}

export function hostSummary(service: Service) {
  if (service.hostHeader?.mode === 'fixed') return '回源 Host · ' + (service.hostHeader.value || '待填写')
  if (service.hostHeader?.mode === 'requestName') return '回源 Host · 客户端主机名'
  if (service.hostHeader?.mode === 'requestAuthority') return '回源 Host · 客户端 Host（保留显式默认端口）'
  return service.preserveHost ? '回源 Host · 客户端 Host（默认端口可能省略）' : ''
}

/** Keep the original editor values when swapping protocols. Strip options
 * only on the outgoing copy, just as serde omits their default values. */
export function serviceDraft(
  input: Service, webPath: string, tcpPath: string, host = hostSelection(input),
): Service {
  const http = input.protocol !== 'tcp' && input.protocol !== 'udp'
  const draft = {
    ...input,
    endpoints: input.endpoints.map(raw => {
      const node = { ...raw }
      if (node.drain === false) delete node.drain
      return node
    }),
    healthPath: http ? webPath : input.protocol === 'tcp' ? tcpPath : '',
    serverName: input.protocol === 'https' ? input.serverName : '',
    retries: input.protocol === 'udp' ? 0 : input.retries,
    preserveHost: http && host.mode === 'preserve' && !host.keepDefaultPort,
    llm: http && !!input.llm,
  }
  if (http && host.mode === 'fixed') draft.hostHeader = { mode:'fixed', value:host.value }
  else if (http && host.mode === 'requestName') draft.hostHeader = { mode:'requestName' }
  else if (http && host.mode === 'preserve' && host.keepDefaultPort) draft.hostHeader = { mode:'requestAuthority' }
  else delete draft.hostHeader
  if (!http || !draft.healthPath || !draft.healthHost) delete draft.healthHost
  if (!http || draft.maxInFlight === 0) delete draft.maxInFlight
  if (!http || draft.responseIdleMs === 0) delete draft.responseIdleMs
  if (draft.attemptTimeoutMs === 0) delete draft.attemptTimeoutMs
  return draft
}

export function allocation(nodes: Endpoint[]) {
  // Standbys form a separate rotation. Maintenance nodes retain their weight
  // in the draft, but contribute no share to either group.
  return [false, true].map(backup => {
    const entries = nodes.flatMap((node, index) =>
      node.drain || !!node.backup !== backup ? [] : [{ index, weight: Math.max(1, node.weight || 1) }])
    const sum = entries.reduce((n, entry) => n + entry.weight, 0)
    return { backup, entries: entries.map(node => ({ index: node.index, share: 100 * node.weight / sum })) }
  }).filter(g => g.entries.length)
}

type Health = GatewayMetrics['health'][number]
export type Sample = { revision: number, at: string, health: Health[] }

/** Match the published revision, protocol and endpoint rather than a mutable
 * row position. The caller keys nodes using the API's bracketed IPv6 spelling. */
export function publishedHealth(
  sample: Sample | undefined, revision: number | undefined, published: Service | undefined,
  draft: Service, address: (host: string, port: number) => string,
) {
  if (!sample || !published || published.id !== draft.id || published.protocol !== draft.protocol ||
      revision !== sample.revision) return []
  const expected = new Map(published.endpoints.map(node => [address(node.host, node.port), !!node.drain]))
  const found = new Map<string, Health>()
  for (const row of sample.health) {
    if (row.service !== published.id || expected.get(row.endpoint) !== row.drain ||
        typeof row.drain !== 'boolean' || typeof row.healthy !== 'boolean' ||
        row.inFlight === undefined || !Number.isSafeInteger(row.inFlight) || row.inFlight < 0) continue
    found.set(row.endpoint, row)
  }
  return draft.endpoints.map(node => found.get(address(node.host, node.port)))
}
