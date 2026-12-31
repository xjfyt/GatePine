import type { AiTarget, AiTargetMetrics, Config, Service } from '../../types'

export const protocols = {openai:'OpenAI 兼容', anthropic:'Anthropic', gemini:'Gemini'}
export const basePaths = {openai:'/v1', anthropic:'/v1', gemini:'/v1beta'}

function loopback(host: string) {
  if (!host.includes(':')) {
    const parts = host.split('.')
    return parts.length === 4 && parts[0] === '127' &&
      parts.every(p => /^(0|[1-9]\d{0,2})$/.test(p) && Number(p) <= 255)
  }
  if (!/^[a-f\d:.]+$/i.test(host)) return false
  try {
    // Rust's IpAddr::to_canonical() also accepts IPv4-mapped loopback addresses.
    const v6 = new URL('http://[' + host + ']').hostname
    return v6 === '[::1]' || /^\[::ffff:7f[\da-f]{2}:[\da-f]{1,4}\]$/.test(v6)
  } catch { return false }
}

export function isLocal(service: Service) {
  return service.endpoints.length > 0 && service.endpoints.every(e => loopback(e.host))
}

export function providerOrigin(service: Service) {
  if (service.endpoints.length !== 1) return ''
  const {host,port} = service.endpoints[0]
  return service.protocol + '://' + (host.includes(':') ? '[' + host + ']' : host) + ':' + port
}

export function keyName(name: string) {
  return /^GATEPINE_AI_[A-Z0-9_]{1,116}$/.test(name)
}

export function serviceIssue(service: Service, keyEnv: string) {
  if (!['http','https'].includes(service.protocol) || !service.endpoints.length ||
      service.preserveHost || service.serverName) {
    return '请选择 HTTP 或 HTTPS 服务，关闭原始 Host 转发并留空回源校验名。'
  }
  const local = isLocal(service)
  if (!local && service.protocol !== 'https') return '非回环地址必须使用 HTTPS。'
  if (!local && !keyEnv) return '请填写供应商密钥的环境变量名。只有回环 IP 可留空。'
  if (keyEnv && !keyName(keyEnv)) return '只填写以 GATEPINE_AI_ 开头的环境变量名，限大写字母、数字、下划线，最多 128 位。'
  if (keyEnv && service.endpoints.length !== 1) return '使用供应商密钥时，服务只能有一个上游节点。'
  return ''
}

function validModel(name: string) {
  return /^[\w.:/-]{1,128}$/.test(name) && !name.includes('..') && name.split('/').every(x => x && x !== '.')
}

function validPath(path: string) {
  if (path === '' || path === '/') return true
  if (!path.startsWith('/') || path.endsWith('/') || path.length > 1024 || /[^!-~]|[?#\\]/.test(path) ||
      path.slice(1).split('/').some(p => !p || p === '.' || p === '..')) return false
  try { decodeURIComponent(path) } catch { return false }
  // Already-normalized paths keep uppercase escapes only for reserved and non-ASCII bytes.
  if (/%(?![0-9A-F]{2})/.test(path)) return false
  return (path.match(/%[0-9A-F]{2}/g) ?? []).every(hex => {
    const byte = Number.parseInt(hex.slice(1),16)
    return byte >= 32 && byte !== 127 && !/[\w.%~/\\-]/.test(String.fromCharCode(byte))
  })
}

export function deploymentIssue(t:AiTarget, config:Config, original?:string) {
  const targets = config.aiTargets ?? []
  if (!original && targets.length >= 512) return '最多支持 512 个模型部署。'
  if (!/^[\w.-]{1,64}$/.test(t.id) || ['.','..'].includes(t.id)) return '部署标识应为 1–64 位英文、数字、点、下划线或连字符。'
  if (targets.some(x => x.id === t.id && x.id !== original)) return '部署标识已被占用。'
  const route = config.routes.find(r => r.action === 'ai' && r.id === t.routeId)
  if (!route) return '请选择一条 AI 路由。'
  if (!config.policies.some(p => route.policyIds.includes(p.id) && p.apiKeyEnv)) return '请先为 AI 路由绑定含 API Key 的访问策略。'
  if (!Object.hasOwn(protocols,t.provider)) return '请选择支持的供应商协议。'
  if (!validModel(t.alias) || !validModel(t.model)) return '别名和模型名应为 1–128 位英文、数字或 . _ : / - ，请检查路径分隔符。'
  if (t.provider === 'gemini' && /[/:]/.test(t.model)) return 'Gemini 模型名不能包含 / 或 : ，请直接填写模型 ID。'
  if (!validPath(t.basePath)) return '基础路径应以 / 开头，除根路径外不得以 / 结尾，最多 1,024 字节。'
  const valid = (n:number, max:number) => Number.isInteger(n) && n >= 0 && n <= max
  if (!valid(t.priority,1000) || !valid(t.weight,1000)) return '优先级和权重应为 0–1,000 的整数。'
  if (!valid(t.maxConcurrency,1024) || !valid(t.rpm,1000000)) return '并发上限应为 0–1,024 的整数，每分钟请求数应为 0–1,000,000 的整数。'
  const service = config.services.find(s => s.id === t.serviceId)
  return service ? serviceIssue(service,t.keyEnv) : '请关联有效的上游服务。'
}

export function saveDeployment(config:Config, target:AiTarget, service?:Service) {
  const previous = config.aiTargets ?? []
  const aiTargets = previous.some(t => t.id === target.id)
    ? previous.map(item => item.id === target.id ? target : item)
    : [...previous,target]
  return {...config,aiTargets,services:service ? [...config.services,service] : config.services}
}

export function removeDeployment(config:Config, id:string) {
  const next = {...config,aiTargets:config.aiTargets?.filter(t => t.id !== id)}
  if (!next.aiTargets?.length) delete next.aiTargets
  return next
}

export function summarize(metrics:AiTargetMetrics[]) {
  return metrics.reduce((sum,m) => {
    sum.requests += m.requests
    sum.errors += m.errors
    sum.active += m.active
    sum.limited += m.limited
    sum.usageSamples += m.usageSamples
    sum.tokens += m.inputTokens + m.outputTokens
    return sum
  }, {requests:0,errors:0,active:0,limited:0,usageSamples:0,tokens:0})
}

export function aliasCount(targets:AiTarget[]) {
  return new Set(targets.map(t => t.routeId + '|' + t.alias)).size
}

// Keep draft edits from showing a different provider's published statistics.
export function sameBackend(current:AiTarget, published?:AiTarget) {
  return published?.id === current.id && current.provider === published.provider &&
    current.serviceId === published.serviceId && current.model === published.model &&
    current.basePath === published.basePath && current.keyEnv === published.keyEnv
}

export function routeOrigin(config:Config, route:Config['routes'][number]) {
  const listener = config.listeners.find(l => l.id === route.listenerId)
  if (!listener || route.host.includes('*')) return ''
  const host = route.host.includes(':') && !route.host.startsWith('[') ? '[' + route.host + ']' : route.host
  return listener.protocol + '://' + host + ':' + listener.port
}
