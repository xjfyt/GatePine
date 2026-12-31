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
