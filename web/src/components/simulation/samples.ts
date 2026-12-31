import type { Affinity, AggregateSource } from '../../types'

// Samples are synthetic routing inputs. They never carry an HTTP body or an
// arbitrary request object. Keep their portable representation deliberately small.
export interface Sample {
  listenerId: string
  host: string
  path: string
  method: string
  headers: Record<string, string>
  query: Record<string, string>
  peerIp?: string
}

type Outcome = 'pass' | 'deny' | 'preflight' | 'redirect' | 'unknown' | 'noMatch'
export type SourceAccess = 'allow' | 'deny' | 'unknown'
interface Branch {
  serviceId: string
  percent: number
  outcome: Outcome
  status?: number
  reasons: string[]
  onlineChecks: string[]
}
export interface Simulation {
  routeId: string
  action: string
  redirectCode?: number
  redirectKeepQuery?: boolean
  canaryServiceId?: string
  canaryPercent?: number
  affinity?: Required<Affinity> & { candidateServiceId?: string }
  aggregate?: { timeoutMs:number; sources:Array<AggregateSource & {access:SourceAccess}> }
  target: string
  path: string
  reasons: string[]
  peerSource: 'direct' | 'forwarded' | 'invalid' | 'unknown'
  policyIds: string[]
  branches: Branch[]
}
export interface Comparison {
  baseRevision: number
  results: { before: Simulation, after: Simulation, changed: boolean, changes: string[] }[]
}

// Never reconstruct Location from the input sample. Both sides of a comparison
// must use their own server result, including the default for older drafts.
export function displayTarget(result: Pick<Simulation,'action'|'target'>) {
  return result.action === 'redirect' ? result.target.split(/[?#]/, 1)[0] : result.target
}

export function hideQuery(result?: Comparison['results'][number]) {
  return result?.before.action === 'redirect' || result?.after.action === 'redirect'
}

export const outcomes: Record<Outcome, string> = {
  pass:'静态检查通过', deny:'拒绝', preflight:'跨域预检', redirect:'重定向', unknown:'待核对', noMatch:'未匹配',
}
export const sources = {direct:'直连地址', forwarded:'转发链', invalid:'来源无效', unknown:'未判定来源'}
export const actions: Record<string,string> = {
  proxy:'反向代理', static:'静态文件', redirect:'重定向', ai:'AI 网关', aggregate:'JSON 聚合', noMatch:'未匹配',
}
export const sampleLimit = 32
export const fileLimit = 1024 * 1024
export const headerNames = ['origin', 'access-control-request-method', 'access-control-request-headers',
  'x-forwarded-for', 'x-region', 'x-version', 'x-env', 'accept', 'content-type', 'content-length']
export const queryNames = ['page', 'size', 'offset', 'limit', 'version', 'v', 'lang', 'region', 'item', 'env', 'mode']
const fields = ['listenerId', 'host', 'method', 'path', 'peerIp', 'headers', 'query']
const bytes = new TextEncoder()

function record(value: unknown): value is Record<string,unknown> {
  return !!value && typeof value === 'object' && !Array.isArray(value)
}

// An empty query is still a query for aggregate GET. Preserve just the
// delimiter in that case. Named values always use the separate query map.
export function sampleTarget(path:string, query:Sample['query']) {
  if (!path.startsWith('/') || /[\s#]/.test(path)) throw new Error('路径应以 / 开头，不含空格与片段。')
  const mark = path.indexOf('?')
  if (mark === -1) return {path,query}
  const entries = new Map(Object.entries(query))
  new URLSearchParams(path.slice(mark+1)).forEach((value,key) => {
    if (entries.has(key)) throw new Error('重复的查询参数 ' + key)
    entries.set(key,value)
  })
  return {path:path.slice(0,mark) + (entries.size ? '' : '?'),query:Object.fromEntries(entries)}
}

function checkedPairs(input: unknown, header: boolean) {
  if (!record(input)) throw new Error('请求头和查询条件须分别为对象。')
  const allowed = header ? headerNames : queryNames
  const pairs = new Map<string,string>()
  for (const [name,value] of Object.entries(input)) {
    const key = header ? name.toLowerCase() : name
    if (!allowed.includes(key)) throw new Error('样例包含不可保留的' + (header ? '请求头' : '查询参数') + '。请查看可用字段。')
    if (pairs.has(key)) throw new Error('样例中的请求头重复。')
    if (typeof value !== 'string' || value !== value.trim() || /[^ -~]/.test(value) ||
        /^(?:bearer|basic)\s/i.test(value) || value.length > 1024) {
      throw new Error('字段值须为脱敏的单行 ASCII 文本，最多 1024 字符。')
    }
    if (key === 'content-length' && !/^\d{1,20}$/.test(value)) throw new Error('Content-Length 请使用数字。')
    if (key === 'origin' && value !== 'null' && !/^https?:\/\/[a-z0-9.[\]:-]+$/i.test(value))
      throw new Error('Origin 仅接受 HTTP 或 HTTPS 来源和 null。')
    if (key === 'x-forwarded-for' && !/^[a-f0-9.:, ]+$/i.test(value))
      throw new Error('X-Forwarded-For 请填写用逗号分隔的测试 IP。')
    pairs.set(key, value)
  }
  return Object.fromEntries([...pairs].sort(([a],[b])=>a.localeCompare(b)))
}

// Never silently discard a condition. An altered sample could make an
// unintended routing change look safe during publication.
function checkedSample(raw: unknown): Sample {
  if (!record(raw) || Object.keys(raw).some(key=>!fields.includes(key))) throw new Error('样例含有无法识别的字段。')
  const { listenerId, host, method, path, peerIp = '' } = raw
  if (typeof listenerId !== 'string' || !/^[a-z0-9_.-]{1,64}$/i.test(listenerId) || ['.','..'].includes(listenerId))
    throw new Error('请核对样例监听器标识。')
  if (typeof method !== 'string' || !/^[A-Z-]{0,32}$/.test(method)) throw new Error('样例请求方法请使用大写字母或连字符。')
  if (typeof host !== 'string' || !/^[a-z0-9.[\]:_-]{0,260}$/i.test(host) || (method && !host))
    throw new Error('样例域名不应包含协议、路径或用户信息。')
  if (typeof peerIp !== 'string' || !/^[0-9a-f.:]{0,45}$/i.test(peerIp)) throw new Error('请核对样例使用的直连 IP。')
  if (typeof path !== 'string' || !path.startsWith('/') || /[^!-~]|[#\\@]|\/\/|\?./.test(path))
    throw new Error('请填写脱敏路径，查询参数请单独指定。')
  const headers = checkedPairs(raw.headers===undefined ? {} : raw.headers, true)
  const query = checkedPairs(raw.query===undefined ? {} : raw.query, false)
  if (path.endsWith('?') && Object.keys(query).length) throw new Error('另有查询参数时，请移除路径末尾的问号。')
  if (!method && (path !== '/' || Object.keys(headers).length || Object.keys(query).length))
    throw new Error('仅 HTTP 样例可填写路径、请求头或查询条件。')
  const sample: Sample = {listenerId, host, method, path, headers, query}
  if (peerIp) sample.peerIp = peerIp
  if (bytes.encode(JSON.stringify(sample)).length > 32768) throw new Error('单项样例最多 32 KiB。')
  return sample
}

export function site(sample: Sample) {
  return [sample.listenerId,sample.host.toLowerCase()].filter(Boolean).join(' · ')
}

export function exportSamples(samples: Sample[]) {
  return JSON.stringify({version:1, samples})
}

export function mergeSamples(current: Sample[], input: unknown[]) {
  if (!input.length || input.length > sampleLimit) throw new Error('每次可加入 1 至 32 条样例。')
  const known = new Set(current.map(sample=>JSON.stringify(sample)))
  const merged = [...current]
  input.forEach((raw, i) => {
    let sample: Sample
    try { sample = checkedSample(raw) }
    catch (err) { throw new Error('第 ' + (i+1) + ' 条 · ' + (err as Error).message) }
    const key = JSON.stringify(sample)
    if (known.has(key)) return
    known.add(key)
    merged.push(sample)
  })
  if (merged.length > sampleLimit || bytes.encode(exportSamples(merged)).length > fileLimit)
    throw new Error('合并后最多 32 条、1 MiB，请先移除不再需要的样例。')
  return merged
}

export function importSamples(current: Sample[], text: string) {
  if (bytes.encode(text).length > fileLimit) throw new Error('样例文件不能超过 1 MiB。')
  let file: unknown
  try { file = JSON.parse(text) }
  catch { throw new Error('样例文件须使用有效的 JSON。') }
  if (!record(file) || file.version!==1 || !Array.isArray(file.samples) || Object.keys(file).length!==2)
    throw new Error('请选择 GatePine 样例文件，格式版本为 1。')
  return mergeSamples(current,file.samples)
}
