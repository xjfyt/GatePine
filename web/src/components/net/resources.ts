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

// Copying is deliberately narrower than authoring a new site. An exact name
// on the same listener cannot turn a private preview into a catch-all route.
export function planSiteCopy(config: Config, source: Site, input: string) {
  const host = input.trim().toLowerCase().replace(/\.$/, '')
  if (!validSite(host) || host.includes('*') || host.includes(':') || /^[\d.]+$/.test(host))
    throw new Error('请填写具体主机名，如 preview.example.com，不含协议、端口、路径、IP 或通配符。')
  const listener = config.listeners.find(l => l.id === source.listener.id)
  if (!listener || listener.protocol !== source.listener.protocol || !['http', 'https'].includes(listener.protocol))
    throw new Error('入口已变更，请重新选择站点。')
  const current: Route[] = []
  const occupied = new Set<string>()
  const overlaps = new Set<string>()
  const dot = host.indexOf('.')
  for (const route of config.routes) {
    occupied.add(route.id)
    if (route.listenerId !== listener.id) continue
    const name = route.host.toLowerCase().replace(/\.$/, '') || '*'
    if (name === host) throw new Error('该域名已绑定本入口，请到原站点管理路由。')
    if (name === source.host) current.push(route)
    if (name === '*' || (dot > 0 && name === '*' + host.slice(dot))) overlaps.add(name)
  }
  if (!current.length || current.length !== source.routes.length ||
      current.some((route,i) => route.id !== source.routes[i].id))
    throw new Error('源站点路由已变更，请重新选择站点。')
  if (current.some(route => route.affinity)) {
    const consumers = consumerPolicies(config)
    for (const route of current) {
      const issue = affinityIssue(route, true, !!route.canaryServiceId, consumers)
      if (issue) throw new Error(route.id + ' · ' + issue)
    }
  }
  if (config.routes.length + current.length > 32768) throw new Error('复制后路由数量将超过 32768 条。')
  let cursor = 0
  const ids = current.map(() => {
    let candidate: string
    do { candidate = host.slice(0, 48) + '-r' + (++cursor) } while (occupied.has(candidate))
    return candidate
  })
  return { host, current, ids, overlaps: [...overlaps] }
}

// Route conditions and policy ordering must remain independent of later
// edits. Do not clone linked services, policy credentials or AI deployments.
export function copySiteDraft(config: Config, source: Site, input: string, confirmed: boolean): Config {
  if (!confirmed) throw new Error('请先确认共享资源与证书提示。')
  const { host, current, ids } = planSiteCopy(config, source, input)
  const routes: Route[] = JSON.parse(JSON.stringify(current))
  for (const [i, route] of routes.entries()) {
    route.id = ids[i]
    route.host = host
  }
  return { ...config, routes: [...config.routes, ...routes] }
}

export function describeTarget(route: Route) {
  if (route.aggregate) return route.aggregate.sources.map(s => s.name).join(' + ')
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
  return validLabels(input)
}

function validLabels(input: string) {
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

function ipv6Value(host: string) {
  // URL normalizes compressed IPv6 and dotted IPv4 suffixes to hex groups.
  const [left, right] = new URL('http://[' + host + ']').hostname.slice(1,-1).split('::')
  const hex = (s: string) => s ? s.split(':').map(n => n.padStart(4,'0')).join('') : ''
  return BigInt('0x' + (right === undefined ? hex(left) : hex(left).padEnd(32 - hex(right).length,'0') + hex(right)))
}

function validIpRule(value: string) {
  const [host = '', bits, ...other] = value.split('/')
  if (other.length || !validAddress(host)) return false
  if (bits === undefined) return true
  if (!/^(0|[1-9]\d{0,2})$/.test(bits)) return false
  if (!host.includes(':')) return Number(bits) <= 32
  // The gateway canonicalizes IPv4-mapped IPv6 peers to IPv4.
  const mapped = (ipv6Value(host) >> 32n) === 0xffffn
  return Number(bits) <= 128 && (!mapped || Number(bits) >= 96)
}

// Merge ranges in each family, including IPv4-mapped addresses. Checking
// individual prefix lengths alone misses complementary ranges.
function coversAll(entries: string[]) {
  const ranges = {32:[] as [bigint,bigint][],128:[] as [bigint,bigint][]}
  for (const entry of entries) {
    const [host, bits] = entry.split('/')
    const v6 = host.includes(':')
    const address = v6 ? ipv6Value(host)
      : host.split('.').reduce((n,b) => (n << 8n) + BigInt(b),0n)
    const width = v6 && (address >> 32n) !== 0xffffn ? 128 : 32
    const shift = bits === undefined ? 0n : BigInt((v6 ? 128 : 32) - Number(bits))
    const start = (BigInt.asUintN(width, address) >> shift) << shift
    ranges[width].push([start,start + (1n << shift)])
  }
  return ([32,128] as const).some(width => {
    let next = 0n
    for (const [start,end] of ranges[width].sort(([a],[b]) => a < b ? -1 : a > b ? 1 : 0)) {
      if (start > next) return false
      if (end > next) next = end
    }
    return next === 1n << BigInt(width)
  })
}

export function trustedProxyIssue(entries: string[]) {
  if (entries.length > 64) return '可信代理最多支持 64 个 IP 或 CIDR 网段。'
  return checkIpList(entries, '可信代理') || (entries.length && coversAll(entries)
    ? '可信代理不能覆盖全部 IPv4 或 IPv6 地址。请缩小到前置代理实际使用的地址。' : '')
}

function checkIpList(entries: string[], label: string) {
  if (entries.length > 256) return label + '最多支持 256 个 IP 或 CIDR 网段。'
  const index = entries.findIndex(entry => !validIpRule(entry))
  return index === -1 ? '' : label + '第 ' + (index+1) + ' 项无效，请填写 IPv4、IPv6 或 CIDR 网段。'
}

export function routeBehavior(r: Route) {
  if (r.aggregate) return 'JSON 聚合 · ' + r.aggregate.sources.length + ' 个来源'
  if (r.action === 'ai') return '按模型别名分配'
  if (r.action === 'redirect') return '重定向 ' + (r.redirectCode || 307) + (r.redirectKeepQuery ? ' · 保留原查询参数' : '')
  const type = r.action === 'static' ? '静态目录' : '代理'
  const rewrite = r.rewritePrefix ? '改写至 ' + r.rewritePrefix : r.stripPrefix ? '去前缀' : ''
  const grouping = r.affinity && (r.affinity.source === 'consumer' ? '调用方保持' : r.affinity.sticky ? 'IP 保持' : 'IP 分流')
  return [type, rewrite, r.spa ? 'SPA' : '', grouping].filter(Boolean).join(' · ')
}

export function consumerPolicies(config: Config) {
  return new Set(config.policies.filter(policy => policy.consumers?.length).map(policy => policy.id))
}

// The checkbox owns rollout state. A previously selected service and percent
// may still be in the editor when the user switches the rollout off.
export function affinityIssue(route: Route, http: boolean, rollout: boolean, consumers: ReadonlySet<string>) {
  const value = route.affinity
  if (!value) return ''
  if (!http || route.action !== 'proxy') return '分组设置仅适用于 HTTP 或 HTTPS 反向代理。'
  if (!['clientIp','consumer'].includes(value.source) ||
      (value.sticky !== undefined && typeof value.sticky !== 'boolean') ||
      Object.keys(value).some(key => key !== 'source' && key !== 'sticky'))
    return '分组设置含有未知或无效字段，请重新选择分组依据。'
  if (value.source === 'clientIp') {
    if (!rollout && !value.sticky) return '关闭灰度后，请开启节点保持或选择默认轮询。'
    return ''
  }
  if (!value.sticky) return '按调用方分组需要开启节点保持。'
  if (rollout && route.canaryPercent !== 100) return '按调用方保持节点仅支持关闭灰度或 100% 切换。部分灰度请选择按来源 IP。'
  if (!consumers.size) return '请先到访问策略创建含业务调用方的策略，再返回绑定。'
  if (route.policyIds.filter(id => consumers.has(id)).length !== 1)
    return '请为该路由绑定一项业务调用方策略。单密钥和外部插件无法提供调用方身份。'
  return ''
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
export function routeOptions(draft: Route, http: boolean, enabled: boolean, services: Service[], consumers: ReadonlySet<string> = new Set()) {
  const issue = affinityIssue(draft, http, enabled, consumers)
  if (issue) throw new Error(issue)
  const result: Pick<Route, 'requestId' | 'exactPath' | 'canaryServiceId' | 'canaryPercent' | 'affinity' | 'redirectKeepQuery'> = {}
  if (!http) return result
  if (draft.requestId) result.requestId = true
  if (draft.action === 'ai') return result
  if (draft.action === 'redirect' && draft.redirectKeepQuery === true) result.redirectKeepQuery = true
  if (draft.exactPath) result.exactPath = true
  if (draft.affinity) result.affinity = { ...draft.affinity }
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
  if (original && !['http', 'https'].includes(value.protocol) &&
      config.routes.some(r => r.listenerId === original && r.requestId))
    return '关联路由已启用请求 ID，请保留 HTTP 或 HTTPS 协议。'
  if (original && !['http', 'https'].includes(value.protocol) &&
      config.routes.some(r => r.listenerId === original && r.redirectKeepQuery))
    return '关联路由已启用保留原查询参数，请保留 HTTP 或 HTTPS 协议。'
  if (original && !['http', 'https'].includes(value.protocol) &&
      config.routes.some(r => r.listenerId === original && r.affinity))
    return '关联路由已启用分组设置，请保留 HTTP 或 HTTPS 协议。'
  if (value.trustedProxies?.length) {
    if (!['http','https'].includes(value.protocol)) return '可信代理仅适用于 HTTP 或 HTTPS 监听器。'
    const issue = trustedProxyIssue(value.trustedProxies)
    if (issue) return issue
  }
  if (!validAddress(value.bind)) return '请填写有效的 IPv4 或 IPv6 监听地址，不含端口。'
  if (!inRange(value.port, 1)) return '监听端口须在 1–65535 之间。'
  if (value.protocol !== 'udp') {
    const source = config.services.find(s => s.aggregatePaths?.length && s.endpoints.some(e => e.port === value.port))
    if (source) return '端口与聚合服务 ' + source.id + ' 的节点相同，请更换监听端口。'
  }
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

// Keep the existing probe form rules. Fixed Host accepts numeric DNS labels
// and a decimal port with leading zeros, within the authority size bound.
function validAuthority(value: string, kind:'probe'|'fixed') {
  if (typeof value !== 'string' || value.length > 259) return false
  const parts = /^(\[[a-f\d.:]+\]|[a-z\d._-]+)(?::(\d+))?$/i.exec(value)
  if (!parts) return false
  const [,host,port] = parts
  if (port && ((kind === 'probe' && port.length > 5) || !inRange(Number(port),1))) return false
  if (host.startsWith('[')) return host.includes(':') && validAddress(host.slice(1,-1))
  return kind === 'probe' ? validHost(host) : validLabels(host)
}

export function checkService(value: Service, config: Config, original?: string) {
  const error = checkId(value.id, config.services, original) || checkNote(value.note || '') ||
    checkIpList(value.allowIps ?? [], '白名单') || checkIpList(value.denyIps ?? [], '黑名单')
  if (error) return error
  if (original && !httpService(value) && config.routes.some(r =>
    r.canaryServiceId && (r.canaryServiceId === original || r.serviceId === original)))
    return '该服务用于灰度分流，请保留 HTTP、HTTPS 或 H2C 协议。'
  if (original && !httpService(value) && config.routes.some(r => r.serviceId === original && r.affinity))
    return '该服务用于节点保持，请保留 HTTP、HTTPS 或 H2C 协议。'
  if (value.llm && !['http','https','h2c'].includes(value.protocol)) return '推理统计仅适用于 HTTP、HTTPS 和 H2C 服务。'
  if (!inRange(value.maxInFlight ?? 0, 0, 1_000_000)) return '服务并发上限须为 0–1,000,000 的整数。'
  if (!inRange(value.responseIdleMs ?? 0, 0, 86_400_000)) return '响应体空闲超时须为 0–86,400,000 毫秒的整数。'
  if (!httpService(value) && (value.maxInFlight || value.responseIdleMs))
    return '并发与响应体空闲限制仅适用于 HTTP、HTTPS 和 H2C 服务。'
  if (!value.endpoints.length) return '请添加至少一个上游节点。'
  if (value.endpoints.length > 256) return '每个服务至多包含 256 个节点。'
  const unique = new Set<string>()
  for (const [index, endpoint] of value.endpoints.entries()) {
    const label = '节点 ' + (index + 1)
    if (!validHost(endpoint.host)) return label + ' 的主机须为域名、IP 或容器名，不含协议和路径。'
    if (!inRange(endpoint.port, 1)) return label + ' 的端口须在 1–65535 之间。'
    if (!inRange(endpoint.weight, 0, 1000)) return label + ' 的权重须在 0–1000 之间。'
    if (endpoint.drain !== undefined && typeof endpoint.drain !== 'boolean') return label + ' 的维护开关须为布尔值。'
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
  if (value.healthHost) {
    if (!httpService(value) || !value.healthPath) return '探活主机需要先配置 HTTP、HTTPS 或 H2C 健康检查路径。'
    if (!validAuthority(value.healthHost,'probe'))
      return '探活主机须为域名或 IP，可附加 1–65535 端口。IPv6 请使用方括号。'
  }
  const header = value.hostHeader
  if (!httpService(value) && (value.preserveHost || header !== undefined))
    return '回源 Host 仅适用于 HTTP、HTTPS 和 H2C 服务。'
  if (header !== undefined) {
    if (value.preserveHost) return '回源 Host 不能同时设置 preserveHost 和 hostHeader。'
    if (header?.mode === 'fixed') {
      if (Object.keys(header).length !== 2 || !validAuthority(header.value,'fixed'))
        return '指定 Host 须为域名或 IP，可附加 1–65535 端口。IPv6 请使用方括号。'
    } else if ((header?.mode !== 'requestName' && header?.mode !== 'requestAuthority') || Object.keys(header).length !== 1) {
      return '回源 Host 设置无效，请重新选择。'
    }
  }
  if (value.serverName && (!validHost(value.serverName) || value.serverName.includes('_'))) return '回源校验名须为域名或 IP。'
  if (!inRange(value.timeoutMs, 0, 3600000)) return '超时时间须在 0–3,600,000 毫秒之间。'
  if (!inRange(value.attemptTimeoutMs ?? 0, 0, value.timeoutMs || 30000))
    return '单次超时须为非负整数，且不能超过总超时 ' + (value.timeoutMs || 30000) + ' 毫秒。'
  if (!inRange(value.retries, 0, 5)) return '重试次数须在 0–5 之间。'
  return ''
}

export function aiApiPath(prefix: string, operation = 'chat/completions') {
  return (prefix === '/' ? '' : prefix) + '/v1/' + operation
}

/** A new AI or aggregate route can create its first consumer policy inline. */
export function prepareRoutePolicy(config: Config, route: Route, create?: Pick<Policy,'id'|'apiKeyEnv'>): Policy | undefined {
  if (route.action !== 'ai' && config.aiTargets?.some(t => t.routeId === route.id))
    throw new Error('该路由仍有模型部署，请先在 AI 网关中解除关联。')
  if (route.policyIds.length + Number(!!create) > 16) throw new Error('每条路由最多绑定 16 项策略。')
  const selected = config.policies.filter(p => route.policyIds.includes(p.id))
  const plugins = selected.filter(p => p.plugin)
  if (plugins.length > 1) throw new Error('同一路由最多绑定一个本机插件，请检查已选策略。')
  if (route.action === 'ai' && plugins[0]?.plugin?.credential === 'bearer')
    throw new Error('AI 路由不能向本机插件转交 Bearer，请使用仅发送请求信息的策略。')
  const keys = new Set(selected.filter(p => p.apiKeyEnv).map(p => p.apiKeyEnv))
  const groups = selected.filter(p => p.consumers?.length)
  if (groups.length > 1 || (groups.length && (keys.size || create)))
    throw new Error('同一路由只能绑定一项业务调用方策略，且不可与单密钥策略混用。')
  if (keys.size > 1) throw new Error('同一路由只能绑定一种调用密钥。')
  if (route.action !== 'ai' && route.action !== 'aggregate') return
  if (route.action === 'ai') {
    if (Object.keys(route.query).length) throw new Error('AI 接口不接受查询参数，请清空高级匹配中的查询条件。')
    if (route.methods.length && !route.methods.some(m => m === 'GET' || m === 'POST'))
      throw new Error('AI 接口需要允许 GET 或 POST，请检查高级匹配中的请求方法。')
  }
  if (keys.size || groups.length) return
  if (!create) throw new Error('请为 ' + (route.action === 'ai' ? 'AI' : 'JSON 聚合') + ' 路由绑定业务调用方或 API Key 策略。')
  const issue = checkId(create.id, config.policies)
  if (issue) throw new Error('调用策略 · ' + issue)
  if (!/^GATEPINE_KEY_[A-Z0-9_]{1,115}$/.test(create.apiKeyEnv))
    throw new Error('请填写以 GATEPINE_KEY_ 开头的环境变量名，限大写字母、数字与下划线。')
  return {
    id:create.id, apiKeyEnv:create.apiKeyEnv, allowIps:[], ratePerSecond:0, maxBodyBytes:0,
    corsOrigin:'', requestHeaders:{}, responseHeaders:{},
  }
}

/** Several deployments or source paths may share one service and route. */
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
    if (route.aggregate) for (const source of route.aggregate.sources) add(source.serviceId, route)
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
