import type { Config, Listener, Route, Service } from '../../types'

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
  if (route.action === 'static') return route.mount
  if (route.action === 'redirect') return route.redirect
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

export function checkListener(value: Listener, config: Config, original?: string) {
  const error = checkId(value.id, config.listeners, original)
  if (error) return error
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
