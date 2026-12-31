import type { Config, Listener, Policy, Route, Service } from '../../types'

export interface Site {
  id: string
  host: string
  listener: Listener
  routes: Route[]
}

/** Group by domain and socket, preserving config order and the original route IDs. */
export function collectSites(config: Config): Site[] {
  const listeners = new Map(config.listeners.map(l => [l.id, l]))
  const byHost = new Map<string, Site>()
  for (const route of config.routes) {
    const listener = listeners.get(route.listenerId)
    if (!listener || !['http', 'https'].includes(listener.protocol)) continue
    const host = route.host.toLowerCase() || '*'
    const key = listener.id + '/' + host
    let site = byHost.get(key)
    if (!site) {
      site = { id: key, host, listener, routes: [] }
      byHost.set(key, site)
    }
    site.routes.push(route)
  }
  return [...byHost.values()]
}

export function describeTarget(route: Route) {
  if (route.action === 'ai') return 'AI 网关'
  if (route.action === 'static') return route.mount
  if (route.action === 'redirect') return route.redirect
  if (route.canaryServiceId) return route.serviceId + ' / ' + route.canaryServiceId
  return route.serviceId
}

export function address(host: string, port: number) {
  return (host.includes(':') && !host.startsWith('[') ? '[' + host + ']' : host) + ':' + port
}

export function validAddress(input: string) {
  if (input.includes(':')) {
    try {
      if (!/^[a-fA-F\d:.]+$/.test(input)) return false
      return new URL('http://[' + input + ']').hostname.startsWith('[')
    } catch { return false }
  }
  const parts = input.split('.')
  return parts.length === 4 && parts.every(x => /^(0|[1-9]\d{0,2})$/.test(x) && Number(x) <= 255)
}

function validHost(input: string) {
  if (/^[.\d]+$/.test(input) || input.includes(':')) return validAddress(input)
  return input.length <= 253 && input.split('.').every(
    x => /^[a-z0-9_](?:[a-z0-9_-]{0,61}[a-z0-9_])?$/i.test(x)
  )
}

export function validSite(host: string) {
  if (host === '*') return true
  if (host.startsWith('[') && host.endsWith(']') && host.includes(':')) return validAddress(host.slice(1,-1))
  const name = host.startsWith('*.') ? host.slice(2) : host
  return !name.includes('_') && validHost(name) && (name === host || !validAddress(name))
}

export function checkNote(note: string) {
  if (/[\p{Cc}\p{Zl}\p{Zp}]/u.test(note)) return '备注请使用单行文字，不含控制字符。'
  if ([...note].length > 512) return '备注最多可填写 512 个字符。'
  return ''
}

export function parseIpList(input: string) {
  return input.split(/[\s,，;；、]+/u).filter(Boolean)
}

function validIpRule(value: string) {
  const [host = '', bits, ...other] = value.split('/')
  if (other.length || !validAddress(host)) return false
  if (bits === undefined) return true
  if (!/^(0|[1-9]\d{0,2})$/.test(bits)) return false
  if (!host.includes(':')) return Number(bits) <= 32
  // The gateway canonicalizes IPv4-mapped IPv6 peers to IPv4.
  const mapped = new URL('http://[' + host + ']').hostname.startsWith('[::ffff:')
  return Number(bits) <= 128 && (!mapped || Number(bits) >= 96)
}

function checkIpList(entries: string[], label: string) {
  if (entries.length > 256) return label + '最多支持 256 个 IP 或 CIDR 网段。'
  const index = entries.findIndex(entry => !validIpRule(entry))
  return index === -1 ? '' : label + '第 ' + (index+1) + ' 项无效，请填写 IPv4、IPv6 或 CIDR 网段。'
}

export function routeBehavior(r: Route) {
  if (r.action === 'ai') return '按模型别名分配'
  if (r.action === 'redirect') return '重定向 ' + (r.redirectCode || 307)
  const type = r.action === 'static' ? '静态目录' : '代理'
  const rewrite = r.rewritePrefix ? '改写至 ' + r.rewritePrefix : r.stripPrefix ? '去前缀' : ''
  return [type, rewrite, r.spa ? 'SPA' : ''].filter(Boolean).join(' · ')
}

export function checkId(id: string, items: { id: string }[], original?: string) {
  if (id === '.' || id === '..' || !/^[a-zA-Z0-9._-]{1,64}$/.test(id)) return '标识限 1–64 位，可使用英文、数字、点、下划线和连字符。'
  if (id !== original && items.some(x => x.id === id)) return '标识已被占用，请更换。'
  return ''
}

function inRange(n: number, min = 0, max = 65535) {
  return Number.isInteger(n) && n >= min && n <= max
}

export function httpService(service: Service) {
  return ['http', 'https', 'h2c'].includes(service.protocol)
}

/** Only emit optional fields for the active protocol and action. */
export function routeOptions(draft: Route, http: boolean, enabled: boolean, services: Service[]) {
  const result: Pick<Route, 'exactPath' | 'canaryServiceId' | 'canaryPercent'> = {}
  if (!http || draft.action === 'ai') return result
  if (draft.exactPath) result.exactPath = true
  if (!enabled || draft.action !== 'proxy') return result
  const { serviceId, canaryServiceId, canaryPercent } = draft
  if (!serviceId || !canaryServiceId || serviceId === canaryServiceId)
    throw new Error('请选择两个不同的主服务和灰度服务。')
  if (![serviceId, canaryServiceId].every(id => services.some(s => s.id === id && httpService(s))))
    throw new Error('主服务和灰度服务均需使用 HTTP、HTTPS 或 H2C。')
  if (canaryPercent === undefined || !inRange(canaryPercent, 1, 100))
    throw new Error('灰度比例须为 1 至 100 的整数。')
  return { ...result, canaryServiceId, canaryPercent }
}

export function checkListener(value: Listener, config: Config, original?: string) {
  const error = checkId(value.id, config.listeners, original)
  if (error) return error
  if (original && !['http', 'https'].includes(value.protocol) &&
      config.routes.some(r => r.listenerId === original && r.action === 'ai')) {
    return '该监听器已关联 AI 路由，请保留 HTTP 或 HTTPS 协议。'
  }
  if (original && !['http', 'https'].includes(value.protocol) &&
      config.routes.some(r => r.listenerId === original && (r.exactPath || r.canaryServiceId)))
    return '该监听器已关联精确路径或灰度分流，请保留 HTTP 或 HTTPS 协议。'
  if (!validAddress(value.bind)) return '请填写有效的 IPv4 或 IPv6 监听地址，不含端口。'
  if (!inRange(value.port, 1)) return '监听端口须在 1–65535 之间。'
  if (!inRange(value.maxConnections, 0, 1000000)) return '连接上限应为 0–1,000,000 的整数。'
  if (value.protocol === 'https' && !value.certificateIds.length) return '请至少绑定一张证书。'
  if (value.protocol === 'https' && value.certificateIds.some(id => !config.certificates.some(c => c.id === id))) {
    return '证书引用不在当前草案，请重新绑定。'
  }
  const conflict = config.listeners.find(l =>
    l.id !== original && l.port === value.port &&
    (l.protocol === 'udp') === (value.protocol === 'udp') &&
    (l.bind === value.bind || l.bind === '::' || value.bind === '::' || (l.bind.includes(':') === value.bind.includes(':') &&
      [l.bind, value.bind].some(s => s === '::' || s === '0.0.0.0')))
  )
  if (conflict) return '监听地址与 ' + conflict.id + ' 冲突，请调整地址、协议或端口。'
  return ''
}

export function checkService(value: Service, config: Config, original?: string) {
  const error = checkId(value.id, config.services, original) || checkNote(value.note || '') ||
    checkIpList(value.allowIps ?? [], '白名单') || checkIpList(value.denyIps ?? [], '黑名单')
  if (error) return error
  if (original && !httpService(value) && config.routes.some(r =>
    r.canaryServiceId && (r.canaryServiceId === original || r.serviceId === original)))
    return '该服务用于灰度分流，请保留 HTTP、HTTPS 或 H2C 协议。'
  if (value.llm && !['http','https','h2c'].includes(value.protocol)) return '推理统计仅适用于 HTTP、HTTPS 和 H2C 服务。'
  if (!value.endpoints.length) return '请添加至少一个上游节点。'
  if (value.endpoints.length > 256) return '每个服务至多包含 256 个节点。'
  const unique = new Set<string>()
  for (const [index, endpoint] of value.endpoints.entries()) {
    const label = '节点 ' + (index + 1)
    if (!validHost(endpoint.host)) return label + ' 的主机须为域名、IP 或容器名，不含协议和路径。'
    if (!inRange(endpoint.port, 1)) return label + ' 的端口须在 1–65535 之间。'
    if (!inRange(endpoint.weight, 0, 1000)) return label + ' 的权重须在 0–1000 之间。'
    const key = address(endpoint.host.toLowerCase(), endpoint.port)
    if (unique.has(key)) return label + ' 的主机和端口重复。'
    unique.add(key)
  }
  if (value.healthPath) {
    if (value.protocol === 'udp') return 'UDP 仅支持被动检查。'
    if (value.protocol === 'tcp') {
      if (value.healthPath !== 'tcp') return 'TCP 仅支持建连探测。'
    } else if (!/^\/[^\s?#\\]*$/.test(value.healthPath) || /\/\/|\/(?:\.\.?)(?:\/|$)/.test(value.healthPath)) {
      return '健康检查须填写规范绝对路径，例如 /health。'
    }
  }
  if (value.serverName && (!validHost(value.serverName) || value.serverName.includes('_'))) return '回源校验名须为域名或 IP。'
  if (!inRange(value.timeoutMs, 0, 3600000)) return '超时时间须在 0–3,600,000 毫秒之间。'
  if (!inRange(value.retries, 0, 5)) return '重试次数须在 0–5 之间。'
  return ''
}

export function aiApiPath(prefix: string, operation = 'chat/completions') {
  return (prefix === '/' ? '' : prefix) + '/v1/' + operation
}

/** An empty gateway can create its first consumer policy with its first AI route. */
export function prepareRoutePolicy(config: Config, route: Route, create?: Pick<Policy,'id'|'apiKeyEnv'>): Policy | undefined {
  if (route.action !== 'ai' && config.aiTargets?.some(t => t.routeId === route.id))
    throw new Error('该路由仍有模型部署，请先在 AI 网关中解除关联。')
  if (route.policyIds.length + Number(!!create) > 16) throw new Error('每条路由最多绑定 16 项策略。')
  const keys = new Set(config.policies.filter(p => route.policyIds.includes(p.id) && p.apiKeyEnv).map(p => p.apiKeyEnv))
  if (keys.size > 1) throw new Error('同一路由只能绑定一种调用密钥。')
  if (route.action !== 'ai') return
  if (Object.keys(route.query).length) throw new Error('AI 接口不接受查询参数，请清空高级匹配中的查询条件。')
  if (route.methods.length && !route.methods.some(m => m === 'GET' || m === 'POST'))
    throw new Error('AI 接口需要允许 GET 或 POST，请检查高级匹配中的请求方法。')
  if (keys.size) return
  if (!create) throw new Error('请为 AI 路由绑定含 API Key 的访问策略。')
  const issue = checkId(create.id, config.policies)
  if (issue) throw new Error('调用策略 · ' + issue)
  if (!/^GATEPINE_KEY_[A-Z0-9_]{1,115}$/.test(create.apiKeyEnv))
    throw new Error('请填写以 GATEPINE_KEY_ 开头的环境变量名，限大写字母、数字与下划线。')
  return {
    id:create.id, apiKeyEnv:create.apiKeyEnv, allowIps:[], ratePerSecond:0, maxBodyBytes:0,
    corsOrigin:'', requestHeaders:{}, responseHeaders:{},
  }
}

/** Resolve indirect AI references once. Several deployments may share one service and route. */
export function resourceLinks(config: Config) {
  const routes = new Map(config.routes.map(r => [r.id, r]))
  const perService = new Map<string, Set<Route>>()
  const perListener = new Map<string, Route[]>()
  function add(id: string, route: Route) {
    if (!perService.has(id)) perService.set(id, new Set())
    perService.get(id)!.add(route)
  }
  for (const route of config.routes) {
    if (route.serviceId) add(route.serviceId, route)
    if (route.canaryServiceId) add(route.canaryServiceId, route)
    if (!perListener.has(route.listenerId)) perListener.set(route.listenerId, [])
    perListener.get(route.listenerId)!.push(route)
  }
  const targets = config.aiTargets ?? []
  const byRoute = new Map<string, typeof targets>()
  const byService = new Map<string, typeof targets>()
  for (const target of targets) {
    if (!byRoute.has(target.routeId)) byRoute.set(target.routeId, [])
    byRoute.get(target.routeId)!.push(target)
    if (!byService.has(target.serviceId)) byService.set(target.serviceId, [])
    byService.get(target.serviceId)!.push(target)
    const route = routes.get(target.routeId)
    if (route) add(target.serviceId, route)
  }
  return { perService, perListener, byRoute, byService }
}
