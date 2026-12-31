import type { GatewayMetrics, LogEntry, Route } from '../../types'

export type LogScope = {
  status?:string
  grpcStatus?:string
  reason?:string
  route?:string
  method?:string
  service?:string
  revision?:string
  withUpstream?:boolean
  upstream?:string
}

const reasons = new Map([
  ['upstream','上游响应'], ['idle_timeout','响应体空闲超时'], ['service_busy','服务并发已满'],
  ['no_healthy','无可用节点'], ['upstream_timeout','等待响应头超时'], ['upstream_error','回源交换失败'],
  ['shutdown','网关停机'], ['invalid_request','请求无效'], ['body_limit','请求体超限'],
  ['forbidden','访问被拒绝'], ['unmatched','未匹配路由'], ['policy','策略处理'],
  ['preflight','跨域预检'], ['static','静态资源'], ['redirect','重定向'], ['ai','AI 网关'],
  ['aggregate','聚合完整'], ['aggregate_partial','聚合部分成功'], ['aggregate_failed','聚合失败'],
  ['aggregate_busy','聚合名额已满'], ['aggregate_timeout','聚合超时'],
  ['cancelled','请求取消'], ['internal','内部错误'], ['invalid_source','来源信息无效'],
  ['stream_error','响应流异常'],
  ['plugin_denied','插件拒绝'], ['plugin_unavailable','插件不可用'],
  ['udp_queue_full','UDP 入站队列满'], ['udp_session_limit','UDP 会话已满'],
  ['udp_receive_error','UDP 接收失败'], ['udp_reply_budget','UDP 回包内存已满'],
  ['udp_reply_timeout','UDP 回包超时'],
])

export function reasonLabel(reason?:string) {
  return reason ? reasons.get(reason) ?? reason : ''
}

const grpcLabels = new Map([
  ['0','正常'], ['1','已取消'], ['2','未知错误'], ['3','参数无效'],
  ['4','超时'], ['5','未找到'], ['6','已存在'], ['7','权限不足'],
  ['8','资源耗尽'], ['9','前置条件不满足'], ['10','操作中止'], ['11','超出范围'],
  ['12','未实现'], ['13','内部错误'], ['14','服务不可用'], ['15','数据丢失'],
  ['16','未认证'], ['missing','缺少状态'], ['invalid','状态无效'], ['cancelled','客户端中断'],
])
export function grpcLabel(code:string, short = false) {
  const text = grpcLabels.get(code)
  if (!text) return code
  if (short) return /^\d+$/.test(code) ? code : text
  return code + ' · ' + text
}

// A non-OK gRPC result can still be part of the 2xx gateway status group.
export function failed(row:LogEntry) {
  return row.grpcStatus == null ? row.status >= 400 : row.status !== 200 || row.grpcStatus !== '0'
}

export type MinuteSample = {
  start:number
  current:boolean
  errors:number
  retained:number
  rows:LogEntry[]
}

// Event timestamps and the minute series both use completion time in UTC.
// Retain only references to this minute's rows, including successful calls
// so that the error filter can be toggled within the same snapshot.
export function minuteSample(
  point:Pick<GatewayMetrics['series'][number],'time'|'errors'>,
  logs:readonly LogEntry[],
  current:boolean,
):MinuteSample|undefined {
  const start = Date.parse(point.time)
  if (!Number.isFinite(start) || start % 60000 || !Number.isSafeInteger(point.errors) || point.errors < 0) return
  const rows:LogEntry[] = []
  let retained = 0
  for (let i=0; i<Math.min(logs.length,100); i++) {
    const row = logs[i]
    const time = Date.parse(row.time)
    if (time >= start && time < start + 60000) {
      rows.push(row)
      if (failed(row)) retained++
    }
  }
  return {start,current,errors:point.errors,retained,rows}
}

export function minuteInWindow(sample:MinuteSample, series:GatewayMetrics['series']) {
  return series.some(point => Date.parse(point.time) === sample.start)
}

type Filters = LogScope & {
  query:string
  method:string
  status:string
  minimumMs:number
  slowestFirst:boolean
}

export function version(row:LogEntry) {
  return row.revision && Number.isSafeInteger(row.revision) && row.revision > 0 ? String(row.revision) : ''
}

export function hasUpstream(row:LogEntry) {
  return !!row.upstream && row.upstream !== '-'
}

export function matchingRevision(row:LogEntry, revision:number) {
  return !!version(row) && row.revision === revision
}

export function similarScope(row:LogEntry) {
  const scope:LogScope = {}
  if (version(row)) scope.revision = version(row)
  if (row.service) scope.service = row.service
  if (row.route) scope.route = row.route
  if (row.reason) scope.reason = row.reason
  if (row.grpcStatus) scope.grpcStatus = row.grpcStatus
  return scope
}

type Branch = 'primary' | 'canary'
type Lane = { service:string; requests:number; errors:number }
export type Rollout = { route:string; planned:number; total:number; primary:Lane; canary:Lane }

// Configuration is a moving target. A service ID by itself does not prove a
// past request was a canary, especially if a route has since been rolled back.
export function branch(row:LogEntry, route:Route | undefined, revision:number):Branch | undefined {
  if (!version(row) || row.revision !== revision || !row.service || row.route !== route?.id ||
      route.action !== 'proxy' || !route.canaryServiceId || !route.canaryPercent) return
  if (row.service === route.canaryServiceId) return 'canary'
  if (row.service === route.serviceId) return 'primary'
}

// Historical labels require an explicit decision recorded by the gateway.
// Never infer an earlier version's routing from the current service map.
export function branchLabel(row:LogEntry, route:Route | undefined, revision:number) {
  if (!row.service || !version(row)) return ''
  if (typeof row.canary === 'boolean') {
    return (row.revision === revision ? '' : '历史') + (row.canary ? '灰度' : '主服务')
  }
  const side = branch(row,route,revision)
  return side === 'canary' ? '灰度' : side === 'primary' ? '主服务' : ''
}

export function rollouts(rows:readonly LogEntry[], routes:readonly Route[], revision:number) {
  const current = new Map(routes.filter(r => r.canaryServiceId).map(r => [r.id,r]))
  const result = new Map<string,Rollout>()
  const lane = (service:string) => ({service, requests:0, errors:0})
  for (const row of rows) {
    // ACL or policy denials can carry the service checked, without having
    // selected a destination. Only include entries with an upstream address.
    if (!hasUpstream(row)) continue
    const route = current.get(row.route)
    const side = branch(row, route, revision)
    if (!side || !route?.canaryServiceId || !route.canaryPercent) continue
    const group = result.get(row.route) ?? {
      route:row.route, planned:route.canaryPercent, total:0,
      primary:lane(route.serviceId), canary:lane(route.canaryServiceId),
    }
    group.total++
    group[side].requests++
    if (failed(row)) group[side].errors++
    result.set(row.route,group)
  }
  return [...result.values()].sort((a,b) => a.route.localeCompare(b.route))
}

// The notes are current configuration hints. Keep the original entries intact
// for export and retain the gateway's newest-first order for equal durations.
export function filterLogs(
  rows:readonly LogEntry[], notes:ReadonlyMap<string,string>, filters:Filters,
  services?:ReadonlyMap<string,string>, revision?:number,
) {
  const { method, status, minimumMs, slowestFirst, route, service } = filters
  const term = filters.query.trim().toLowerCase()
  const found = rows.filter(row => {
    if (method && row.method !== method) return false
    if (route && row.route !== route) return false
    if (service && row.service !== service) return false
    if (filters.reason && row.reason !== filters.reason) return false
    if (filters.revision && (version(row) || '0') !== filters.revision) return false
    if (filters.withUpstream && !hasUpstream(row)) return false
    if (filters.upstream && (!hasUpstream(row) || row.upstream !== filters.upstream)) return false
    if (row.durationMs < minimumMs) return false
    if (filters.grpcStatus && (!row.grpcStatus || (filters.grpcStatus !== 'all' && row.grpcStatus !== filters.grpcStatus))) return false
    if (status === 'error' && !failed(row)) return false
    if (status !== 'all' && status !== 'error' && Math.floor(row.status / 100) !== Number(status)) return false
    if (!term) return true
    const showNote = revision == null || matchingRevision(row,revision)
    return [row.route, row.upstream, row.method, String(row.status), row.service, row.requestId,
      row.reason, reasonLabel(row.reason), row.grpcStatus && 'gRPC ' + grpcLabel(row.grpcStatus),
      version(row) ? 'v' + version(row) : '', showNote ? notes.get(row.route) : '',
      showNote && row.service ? services?.get(row.service) : '']
      .some(field => field?.toLowerCase().includes(term))
  })
  return slowestFirst ? found.sort((a,b) => b.durationMs - a.durationMs) : found
}
