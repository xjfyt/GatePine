import type { Policy, Route } from '../../types'

// Only prevent the loss of an existing binding. A draft route that is still
// being assembled remains editable until server-side publish validation.
export function removesAiKey(
  route:Pick<Route,'action'|'policyIds'>,
  policies:ReadonlyMap<string,Pick<Policy,'apiKeyEnv'>>,
  next:Pick<Policy,'id'|'apiKeyEnv'>,
  bound:boolean,
) {
  return route.action==='ai' && !!policies.get(next.id)?.apiKeyEnv &&
    route.policyIds.includes(next.id) && (!bound || !next.apiKeyEnv) &&
    !route.policyIds.some(id=>id!==next.id && policies.get(id)?.apiKeyEnv)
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
    p.id, p.note ?? '', p.apiKeyEnv, ...policyOrigins(p), ...p.allowIps, ...(p.denyIps ?? []),
    ...Object.keys(p.requestHeaders), ...Object.keys(p.responseHeaders),
    ...(p.removeRequestHeaders ?? []), ...(p.removeResponseHeaders ?? []),
  ]
}
