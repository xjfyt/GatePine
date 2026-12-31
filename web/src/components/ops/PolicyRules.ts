import type { Consumer, Policy, Route } from '../../types'

type Auth = Pick<Policy,'apiKeyEnv'|'consumers'>

function authenticated(p?: Auth) {
  return Boolean(p?.apiKeyEnv || p?.consumers?.length)
}

export function authConflict(a: Auth, b: Auth) {
  return authenticated(a) && authenticated(b) &&
    Boolean(a.consumers?.length || b.consumers?.length || a.apiKeyEnv !== b.apiKeyEnv)
}

// Only prevent the loss of an existing binding. A draft route that is still
// being assembled remains editable until server-side publish validation.
export function removesRequiredAuth(
  route:Pick<Route,'action'|'policyIds'>,
  policies:ReadonlyMap<string,Auth>,
  next:Auth & {id:string},
  bound:boolean,
) {
  return (route.action==='ai' || route.action==='aggregate') && authenticated(policies.get(next.id)) &&
    route.policyIds.includes(next.id) && (!bound || !authenticated(next)) &&
    !route.policyIds.some(id=>id!==next.id && authenticated(policies.get(id)))
}

const aggregateHeaders = new Set(['content-type','cache-control','content-length','content-encoding','transfer-encoding'])

// The route editor, a shared policy edit and batch binding must agree.
export function routePolicyIssue(route:Pick<Route,'action'|'aggregate'|'redirectKeepQuery'>, policy:Policy) {
  if (route.action === 'aggregate') return aggregatePolicyIssue(policy, route.aggregate?.timeoutMs)
  if (route.action === 'redirect' && route.redirectKeepQuery) {
    const headers = [...Object.keys(policy.responseHeaders ?? {}), ...(policy.removeResponseHeaders ?? [])]
    if (headers.some(name => name.toLowerCase() === 'location'))
      return '保留原查询参数时，策略不能设置或删除响应头 Location。'
  }
  return ''
}

export function aggregatePolicyIssue(policy:Policy, timeoutMs = 1000) {
  if (Object.keys(policy.requestHeaders ?? {}).length || policy.removeRequestHeaders?.length)
    return 'JSON 聚合不支持设置或删除请求头。'
  const headers = [...Object.keys(policy.responseHeaders ?? {}), ...(policy.removeResponseHeaders ?? [])]
  const blocked = headers.find(name => aggregateHeaders.has(name.toLowerCase()))
  if (blocked) return 'JSON 聚合不能设置或删除响应头 ' + blocked + '。'
  if (policy.plugin && (policy.plugin.timeoutMs || 500) >= timeoutMs)
    return '插件超时必须小于聚合总时限 ' + timeoutMs + ' 毫秒。'
  return ''
}

// A single shared API key has no per-caller identity. Check the edited policy
// alongside existing bindings before mutating any route in a shared draft.
export function removesAffinityIdentity(
  route:Pick<Route,'affinity'|'policyIds'>,
  policies:ReadonlyMap<string,Auth>,
  next:Auth & {id:string},
  bound:boolean,
) {
  return route.affinity?.source==='consumer' && route.policyIds.includes(next.id) &&
    !!policies.get(next.id)?.consumers?.length && (!bound || !next.consumers?.length) &&
    !route.policyIds.some(id=>id!==next.id && policies.get(id)?.consumers?.length)
}

type Plugin = NonNullable<Policy['plugin']>
export type PluginDraft = Plugin & { enabled:boolean }

// The dialog never writes through to an existing policy while editing.
export function pluginDraft(plugin?:Plugin):PluginDraft {
  return {
    enabled:!!plugin, id:plugin?.id ?? '', timeoutMs:plugin?.timeoutMs ?? 0,
    credential:plugin?.credential === '' ? 'none' : plugin?.credential ?? 'none',
    report:plugin?.report ?? false,
  }
}

export function pluginFields(draft:PluginDraft, aiBound:boolean):Plugin|undefined {
  if (!draft.enabled) return undefined
  const { id, timeoutMs, credential, report } = draft
  if (typeof id !== 'string' || !/^[a-zA-Z0-9_-]{1,32}$/.test(id))
    throw Error('插件标识需为 1–32 位英文字母、数字、横线或下划线。')
  if (!Number.isInteger(timeoutMs) || timeoutMs < 0 || timeoutMs > 5_000)
    throw Error('插件超时需为 0–5000 的整数，填 0 使用默认的 500 毫秒。')
  if (credential !== 'none' && credential !== 'bearer')
    throw Error('请选择要发送给插件的凭据范围。')
  if (credential === 'bearer' && aiBound)
    throw Error('本策略绑定了 AI 路由。请选择「仅请求信息」或解除 AI 路由绑定。')
  if (typeof report !== 'boolean') throw Error('插件完成报告设置无效。')
  return { id, timeoutMs, credential, report }
}

export function pluginConflict(a:Pick<Policy,'plugin'>, b:Pick<Policy,'plugin'>) {
  return Boolean(a.plugin && b.plugin)
}

export function bindingChanges(current:readonly string[], next:readonly string[]) {
  const old = new Set(current)
  const chosen = new Set(next)
  return {
    added:next.filter(id => !old.has(id)),
    removed:current.filter(id => !chosen.has(id)),
  }
}

// Only change rows actually displayed, even when the search matches more than one page.
export function selectBindings(current:readonly string[], displayed:readonly Pick<Route,'id'>[], select:boolean) {
  const next = new Set(current)
  for (const route of displayed) {
    if (select) next.add(route.id)
    else next.delete(route.id)
  }
  return [...next]
}

export function policyOrder(ids:string[], id:string, enabled:boolean):string[] {
  if (enabled === ids.includes(id)) return ids
  return enabled ? [...ids, id] : ids.filter(item => item !== id)
}

export type ConsumerRow = {
  id:string; note:string; keyEnvs:string; models:string; rpm:number; maxConcurrency:number; tpm:number
}
export function consumerRows(consumers: Consumer[] = []): ConsumerRow[] {
  return consumers.map(c => ({
    id:c.id, note:c.note ?? '', keyEnvs:c.keyEnvs.join('\n'), models:c.models.join('\n'), rpm:c.rpm,
    maxConcurrency:c.maxConcurrency ?? 0, tpm:c.tpm ?? 0,
  }))
}

export class ConsumerIssue extends Error {
  index: number
  constructor(index: number, message: string) {
    super('调用方第 ' + (index + 1) + ' 项' + message)
    this.index = index
  }
}

export function consumerFields(rows: ConsumerRow[], apiKeyEnv: string, others: number): Consumer[] {
  if (rows.length && apiKeyEnv) throw Error('请先清空「访问控制」中的 API Key 环境变量，或移除业务调用方。')
  if (rows.length > 64) throw Error('每个策略最多允许 64 个调用方。')
  if (rows.length + others > 1024) throw Error('全部策略合计最多允许 1024 个调用方。')
  const ids = new Set<string>()
  const keys = new Set<string>()
  return rows.map(({id,note,keyEnvs:refs,models:aliases,rpm,maxConcurrency=0,tpm=0}, i) => {
    if (!/^[a-zA-Z0-9_.-]{1,64}$/.test(id) || id === '.' || id === '..')
      throw new ConsumerIssue(i, '标识需为 1–64 位英文字母、数字、点、横线或下划线，不能为 . 或 ..。')
    if (ids.has(id)) throw new ConsumerIssue(i, '标识重复。')
    ids.add(id)
    if (/[\p{Cc}\p{Zl}\p{Zp}]/u.test(note) || [...note].length > 512)
      throw new ConsumerIssue(i, '备注需为单行文字，最多 512 个字符。')
    const keyEnvs = entries(refs)
    if (keyEnvs.length < 1 || keyEnvs.length > 4 || keyEnvs.some(k => !/^GATEPINE_KEY_[A-Z0-9_]{1,115}$/.test(k)))
      throw new ConsumerIssue(i, '需要 1–4 个以 GATEPINE_KEY_ 开头的环境变量名，只允许大写字母、数字和下划线，每个最多 128 位。')
    for (const key of keyEnvs) {
      if (keys.has(key)) throw new ConsumerIssue(i, '密钥环境变量名在同一策略中不能重复。')
      keys.add(key)
    }
    const models = entries(aliases)
    if ((aliases.trim() && !models.length) || models.length > 128 || new Set(models).size !== models.length)
      throw new ConsumerIssue(i, '最多允许 128 个不同的模型别名，留空表示不限。')
    if (models.some(name => !/^[\w.:/-]{1,128}$/.test(name) || name.includes('..') ||
        name.split('/').some(segment => !segment || segment === '.')))
      throw new ConsumerIssue(i, '模型别名需为 1–128 位英文、数字或 . _ : / - ，请检查路径分隔符。')
    if (!Number.isInteger(rpm) || rpm < 0 || rpm > 1_000_000)
      throw new ConsumerIssue(i, '每分钟请求数需为 0–1,000,000 的整数。')
    if (!Number.isInteger(maxConcurrency) || maxConcurrency < 0 || maxConcurrency > 1_000_000)
      throw new ConsumerIssue(i, '并发上限需为 0–1,000,000 的整数。')
    if (!Number.isInteger(tpm) || tpm < 0 || tpm > 4_294_967_295)
      throw new ConsumerIssue(i, '每分钟 Token 数需为 0–4,294,967,295 的整数。')
    return {
      id, ...(note ? {note} : {}), keyEnvs, models, rpm,
      ...(maxConcurrency ? {maxConcurrency} : {}), ...(tpm ? {tpm} : {}),
    }
  })
}

export interface CorsDraft {
  mode:'off'|'specific'|'all'
  origins:string
  headers:string
  credentials:boolean
  maxAge:number
}

function validAddress(input: string) {
  const [address, bits, ...extra] = input.split('/')
  const v6 = address.includes(':')
  if (extra.length || (bits != null && (!/^\d{1,3}$/.test(bits) || +bits > (v6 ? 128 : 32)))) return false
  if (v6) {
    if (!/^[0-9a-f:.]+$/i.test(address)) return false
    try { new URL('http://[' + address + ']/'); return true } catch { return false }
  }
  const octets = address.split('.')
  return octets.length === 4 && octets.every(v => /^(0|[1-9]\d{0,2})$/.test(v) && +v < 256)
}

export function parseAddresses(text: string, label: string): string[] {
  const entries = [...new Set(text.split(/[\s,，]+/).filter(Boolean))]
  if (entries.length > 256) throw Error(label + '最多允许 256 项')
  const invalid = entries.find(ip => !validAddress(ip))
  if (invalid) throw Error(label + '包含无效的 IP 或网段 ' + invalid)
  return entries
}

export function policyOrigins(p: Policy) {
  return p.corsOrigin ? [p.corsOrigin] : (p.corsOrigins ?? [])
}

export function corsDraft(p: Policy): CorsDraft {
  const items = policyOrigins(p)
  const wildcard = items.length === 1 && items[0] === '*'
  return {
    mode: wildcard ? 'all' : items.length ? 'specific' : 'off',
    origins: wildcard ? '' : items.join('\n'),
    headers: (p.corsHeaders ?? []).join(', '),
    credentials: p.corsCredentials ?? false,
    maxAge: p.corsMaxAge ?? 0,
  }
}

function validOrigin(origin: string) {
  if (origin.length > 512 || !/^https?:\/\/[^\s/?#@*\\]+$/.test(origin)) return false
  try { return new URL(origin).origin === origin } catch { return false }
}

function entries(raw: string): string[] {
  return raw.split(/[,，\n]+/).map(item => item.trim()).filter(Boolean)
}

// The server accepts one legacy source or a source list. Never emit both.
export function corsFields(draft: CorsDraft): Pick<Policy,'corsOrigin'|'corsOrigins'|'corsHeaders'|'corsCredentials'|'corsMaxAge'> {
  if (draft.mode === 'off') {
    return { corsOrigin:'', corsOrigins:[], corsHeaders:[], corsCredentials:false, corsMaxAge:0 }
  }
  const origins = draft.mode === 'all' ? ['*'] : entries(draft.origins)
  if (!origins.length) throw Error('请填写至少一个允许的来源。')
  if (origins.length > 64) throw Error('最多可指定 64 个跨域来源。')
  if (new Set(origins).size !== origins.length) throw Error('允许的跨域来源不能重复。')
  if (draft.mode === 'specific' && !origins.every(validOrigin)) {
    throw Error('请输入完整的小写 HTTP(S) 来源，不含通配符、默认端口、路径或尾斜线。')
  }
  if (draft.mode === 'all' && draft.credentials) throw Error('所有来源不能同时允许携带凭据。')
  if (!Number.isInteger(draft.maxAge) || draft.maxAge < 0 || draft.maxAge > 86400) {
    throw Error('预检缓存时间应为 0–86400 秒的整数。')
  }
  const headers = entries(draft.headers).map(name => name.toLowerCase())
  if (headers.length > 64) throw Error('预检请求头白名单最多允许 64 项。')
  if (new Set(headers).size !== headers.length) throw Error('预检请求头名称重复。')
  if (headers.some(h => h.length > 128 || h === '*' || !/^[!#$%&'*+.^_|\x60~\w-]+$/.test(h))) {
    throw Error('请只填写有效的请求头名称，每项最多 128 位，不含冒号、值或通配符。')
  }
  return {
    corsOrigin:origins.length===1 ? origins[0] : '',
    corsOrigins:origins.length===1 ? [] : origins,
    corsHeaders:headers,
    corsCredentials:draft.credentials,
    corsMaxAge:draft.maxAge,
  }
}

function signature(rule: Policy) {
  const origins = policyOrigins(rule)
  if (!origins.length) return ''
  return JSON.stringify([
    [...origins].sort(), (rule.corsHeaders ?? []).map(h => h.toLowerCase()).sort(),
    rule.corsCredentials ?? false, rule.corsMaxAge ?? 0,
  ])
}

export function corsConflict(a: Policy, b: Policy): boolean {
  const left = signature(a)
  if (!left) return false
  const right = signature(b)
  return !!right && left !== right
}

// Extract editable rows from the wire shape without sharing arrays with the live draft.
export type HeaderRow = { mode:'set'|'remove'; name:string; value:string }

export function headerRows(set: Record<string,string>, remove: string[] = []): HeaderRow[] {
  return [
    ...Object.entries(set).map(([name,value]) => ({ mode: 'set' as const, name, value })),
    ...remove.map(name => ({ mode: 'remove' as const, name, value: '' })),
  ]
}

const encoder = new TextEncoder()
const protectedHeaders = new Set([
  'host', 'content-length', 'connection', 'transfer-encoding', 'upgrade', 'authorization',
  'cookie', 'set-cookie', 'x-api-key', 'proxy-authorization', 'proxy-authenticate', 'proxy-connection',
  'trailer', 'keep-alive', 'te', 'expect', 'forwarded', 'x-real-ip', 'vary',
])
const requiredHeaders = new Set([
  'content-encoding', 'content-range', 'content-type', 'grpc-status', 'grpc-message',
  'grpc-status-details-bin', 'location', 'cache-control', 'www-authenticate', 'retry-after',
])

export function headerFields(rows: HeaderRow[], label: string) {
  const set = new Map<string,string>()
  const remove = new Set<string>()
  for (const [index,row] of rows.entries()) {
    const field = label + '第 ' + (index + 1) + ' 项'
    // Check the original spelling before lowercasing. Unicode case folding can produce ASCII.
    if (row.name.length > 128 || !/^[!#$%&'*+.^_|\x60~\w-]+$/.test(row.name)) {
      throw Error(field + '名称无效，请填写 1–128 位 HTTP 头名称')
    }
    const name = row.name.toLowerCase()
    if (protectedHeaders.has(name) || name.startsWith('x-forwarded-') || name.startsWith('access-control-')) {
      throw Error(field + '不能改写 ' + name)
    }
    if (row.mode === 'remove' ? set.has(name) : remove.has(name)) {
      throw Error(field + '不能同时设置和删除 ' + name)
    }
    if (set.has(name) || remove.has(name)) throw Error(field + '名称重复，请检查 ' + name)
    if (row.mode === 'remove') {
      if (requiredHeaders.has(name)) throw Error(field + '不能删除 ' + name)
      if (remove.size >= 32) throw Error(label + '最多删除 32 项')
      remove.add(name)
    } else {
      if (set.size >= 32) throw Error(label + '最多设置 32 项')
      if (encoder.encode(row.value).length > 4096) throw Error(field + '值不能超过 4096 字节')
      if (/[\x00-\x08\x0a-\x1f\x7f]/.test(row.value)) throw Error(field + '值包含无效字符')
      set.set(name, row.value)
    }
  }
  return { set: Object.fromEntries(set), remove: [...remove] }
}

// Index names, never header values. A policy may contain internal routing metadata.
export function policyTerms(p: Policy) {
  return [
    p.id, p.note ?? '', p.apiKeyEnv, p.plugin?.id ?? '', ...policyOrigins(p), ...p.allowIps, ...(p.denyIps ?? []),
    ...(p.consumers ?? []).flatMap(c => [c.id, c.note ?? '', ...c.models]),
    ...Object.keys(p.requestHeaders), ...Object.keys(p.responseHeaders),
    ...(p.removeRequestHeaders ?? []), ...(p.removeResponseHeaders ?? []),
  ]
}
