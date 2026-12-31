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
      service.preserveHost || service.hostHeader !== undefined || service.serverName) {
    return '请选择 HTTP 或 HTTPS 服务，回源 Host 使用目标节点并留空回源校验名。'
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
  const auth = config.policies.filter(p => route.policyIds.includes(p.id) && (p.apiKeyEnv || p.consumers?.length))
  if (!auth.length) return '请先为 AI 路由绑定含 API Key 或业务调用方的访问策略。'
  if (auth.some(p => p.consumers?.length && (auth.length > 1 || p.apiKeyEnv)) ||
      new Set(auth.map(p => p.apiKeyEnv)).size > 1) return '每条 AI 路由只能使用一组业务调用方或同一 API Key。'
  if (!Object.hasOwn(protocols,t.provider)) return '请选择支持的供应商协议。'
  if (t.task !== undefined && t.task !== '' && !Object.hasOwn(taskLabels,t.task)) return '请选择支持的任务类型。'
  if (t.provider !== 'openai' && t.task && t.task !== 'chat') return '向量和 Responses 仅可用于 OpenAI 兼容协议。'
  if (t.capabilities != null) {
    const allowed = capabilityOptions(t)
    if (!Array.isArray(t.capabilities) || t.capabilities.some(k => !allowed.includes(k))) {
      return '模型能力与当前协议或任务不兼容。'
    }
    if (new Set(t.capabilities).size !== t.capabilities.length) return '模型能力不能重复。'
    if (t.capabilities.includes('streamUsage') && !t.capabilities.includes('stream')) {
      return '流式用量需要同时启用流式输出。'
    }
  }
  if (!validModel(t.alias) || !validModel(t.model)) return '别名和模型名应为 1–128 位英文、数字或 . _ : / - ，请检查路径分隔符。'
  if (t.provider === 'gemini' && /[/:]/.test(t.model)) return 'Gemini 模型名不能包含 / 或 : ，请直接填写模型 ID。'
  if (!validPath(t.basePath)) return '基础路径应以 / 开头，除根路径外不得以 / 结尾，最多 1,024 字节。'
  const valid = (n:number, max:number) => Number.isInteger(n) && n >= 0 && n <= max
  if (!valid(t.priority,1000) || !valid(t.weight,1000)) return '优先级和权重应为 0–1,000 的整数。'
  if (!valid(t.maxConcurrency,1024) || !valid(t.rpm,1000000)) return '并发上限应为 0–1,024 的整数，每分钟请求数应为 0–1,000,000 的整数。'
  if (!valid(t.tpm === undefined ? 0 : t.tpm,1_000_000_000)) return '每分钟 Token 上限应为 0–1,000,000,000 的整数。'
  const service = config.services.find(s => s.id === t.serviceId)
  return service ? serviceIssue(service,t.keyEnv) : '请关联有效的上游服务。'
}

export function saveDeployment(config:Config, target:AiTarget, service?:Service) {
  // Match serde defaults. Saving an unchanged legacy deployment must not
  // leave an empty task or a zero TPM limit in the pending configuration.
  target = {...target}
  if (target.task === '') delete target.task
  if (target.tpm === 0) delete target.tpm
  if (target.capabilities == null) delete target.capabilities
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

export const taskLabels = {chat:'对话', embeddings:'向量', responses:'Responses'} as const
export type Task = keyof typeof taskLabels
export const operations = {chat:'chat/completions', embeddings:'embeddings', responses:'responses'} as const

const capabilityLabels: Record<string,string> = {
  stream:'流式输出', streamUsage:'流式用量', tools:'工具调用',
  vision:'图片输入', jsonObject:'JSON 对象', jsonSchema:'JSON Schema',
}
const allCapabilities = Object.keys(capabilityLabels)
export function capabilityName(task:AiTarget['task'], key:string) {
  return task === 'responses' && key === 'tools' ? '函数调用' : capabilityLabels[key]
}

export function capabilityOptions(target:Pick<AiTarget,'task'|'provider'>) {
  if (target.task === 'embeddings') return []
  if (target.task === 'responses') return target.provider === 'openai'
    ? ['stream','tools','jsonObject','jsonSchema'] : []
  return allCapabilities.filter(k => !(k === 'jsonObject' && target.provider === 'anthropic'))
}

// An empty declaration is meaningful. Pruning must never turn it into implicit
// protocol defaults or silently enable additional features on a provider switch.
export function pruneCapabilities(target:AiTarget) {
  const supported = capabilityOptions(target)
  const current = target.capabilities
  return current?.filter(k => supported.includes(k) &&
    (k !== 'streamUsage' || current.includes('stream')))
}

export function capabilityLabel(target:AiTarget) {
  if (target.capabilities == null) return target.task === 'responses'
    ? '文本 · 流式输出（默认）' : '按协议默认行为'
  return target.capabilities.map(k => capabilityName(target.task,k)).join(' · ') || '仅基础非流式请求'
}

// A deployment can support several formats. A request chooses one format,
// independently of streaming. This helper only changes the local preview.
export function togglePreview(selected:readonly string[], key:string) {
  if (selected.includes(key)) {
    return selected.filter(k => k !== key && !(key === 'stream' && k === 'streamUsage'))
  }
  const next = selected.filter(k => !(key === 'jsonObject' && k === 'jsonSchema') &&
    !(key === 'jsonSchema' && k === 'jsonObject'))
  if (key === 'streamUsage' && !next.includes('stream')) next.push('stream')
  next.push(key)
  return next
}

function satisfies(t:AiTarget, task:Task, requested:readonly string[]) {
  if (!requested.length) return true
  const supported = capabilityOptions({provider:t.provider,task})
  // Older Responses deployments did not opt into functions or structured output.
  // Chat's undeclared policy continues to follow its adapter's defaults.
  const enabled = t.capabilities ?? (task === 'responses' ? ['stream'] : supported)
  return requested.every(key => supported.includes(key) && enabled.includes(key))
}

// Show what a different *preview* would match. Keep the same alias and task,
// never union capabilities across deployments or relax the actual request.
export function responseAlternatives(members:AiTarget[], selected:readonly string[]) {
  const responses = members.filter(t => t.task === 'responses')
  return selected.flatMap(key => {
    const remaining = togglePreview(selected,key)
    const count = responses.filter(t => satisfies(t,'responses',remaining)).length
    return count ? [{key,count}] : []
  })
}

// The legacy OpenAI protocol supports embeddings as well as chat. Responses
// has different semantics and must always be opted into on an individual row.
export function tasks(t:AiTarget):Task[] {
  if (t.task) return [t.task]
  return t.provider === 'openai' ? ['chat', 'embeddings'] : ['chat']
}

export function taskLabel(t:AiTarget) {
  return tasks(t).map(k => taskLabels[k]).join(' · ')
}

export function scheduledAliases(targets:AiTarget[]) {
  type Alias = {id:string;route:string;name:string;members:AiTarget[];tasks:Task[]}
  const groups = new Map<string,Alias>()
  for (const t of targets) {
    const id = t.routeId + '|' + t.alias
    const group:Alias = groups.get(id) ?? {id,route:t.routeId,name:t.alias,members:[],tasks:[]}
    group.members.push(t)
    for (const task of tasks(t)) if (!group.tasks.includes(task)) group.tasks.push(task)
    groups.set(id,group)
  }
  return Array.from(groups.values())
}

// Planned shares are conditional on the selected priority and task. Never
// add requests across tasks, or suggest these are measured traffic ratios.
export function schedule(members:AiTarget[], task:Task, capabilities:string|readonly string[] = []) {
  const selected = typeof capabilities === 'string' ? (capabilities ? [capabilities] : []) : capabilities
  const priorities = new Map<number,AiTarget[]>()
  for (const t of members) {
    if (!tasks(t).includes(task) || !satisfies(t,task,selected)) continue
    const tier = priorities.get(t.priority) ?? []
    tier.push(t)
    priorities.set(t.priority,tier)
  }
  return [...priorities.entries()].sort(([a],[b]) => a-b).map(([priority,targets]) => {
    const total = targets.reduce((n,t) => n+(t.weight || 1),0)
    const entries = targets.map(target => ({target,share:100*(target.weight || 1)/total}))
    return {priority,entries}
  })
}

export function quotaRows(target:AiTarget, stats?:AiTargetMetrics) {
  const rows = [
    {label:'并发',used:stats?.active,limit:target.maxConcurrency || 32},
    {label:'分钟请求',used:stats?.windowRequests,limit:target.rpm},
    {label:'分钟 Token',used:stats?.windowTokens,limit:target.tpm || 0},
  ]
  return rows.map(row => {
    const percent = row.used != null && row.limit > 0 ? 100*row.used/row.limit : undefined
    return {...row,percent,full:percent != null && percent >= 100}
  })
}

export function quotaStatus(target:AiTarget, stats?:AiTargetMetrics) {
  if (!stats) return '等待指标'
  if (stats.cooldownSeconds) return '冷却 ' + stats.cooldownSeconds + ' 秒'
  const full = quotaRows(target,stats).find(q => q.full)
  if (full) return full.label + ' 已满'
  if (stats.windowTokens == null || stats.windowRequests == null) return '缺少窗口指标'
  return ''
}

export function sameLimits(a:AiTarget,b:AiTarget) {
  return (a.maxConcurrency || 32) === (b.maxConcurrency || 32) &&
    (a.tpm || 0) === (b.tpm || 0) && a.rpm === b.rpm
}
