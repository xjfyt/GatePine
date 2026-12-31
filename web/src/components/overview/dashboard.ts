import type { GatewayMetrics, PluginMetrics } from '../../types'

// Active requests include HTTP and L4. They are neither connection slots nor
// a count of SSE streams. Never apply their current value to a historical point.
export function trendActivity(m:GatewayMetrics, points:GatewayMetrics['series']) {
  const live = m.active > 0 || (m.llm?.activeStreams ?? 0) > 0
  const waiting = live && !points.some(p => p.requests > 0)
  return {
    firstPending:live && m.requests === 0,
    preferTraffic:waiting && points.some(p => p.bytesIn > 0 || p.bytesOut > 0),
    pending:waiting && m.active > 0 ? m.active : 0,
  }
}

export interface DashboardLink {
  target:'logs'|'nodes'|'plugins'|'sessions'|'streams'|'process'
  name:string
  value?:number
  detail:string
  tone?:'error'|'notice'
}

// Occupancy is current. A failed report is a different event from an
// authorization error. Never add the two or count policy denials as outages.
function pluginLink(p:PluginMetrics):DashboardLink|undefined {
  const full = (p.concurrencyLimit > 0 && p.inFlight >= p.concurrencyLimit)
    || (p.reportCapacity > 0 && p.reportPending >= p.reportCapacity)
  if (full) return {target:'plugins',name:'插件名额已满',detail:'查看插件当前授权与报告占用',tone:'notice'}
  if (p.reportFailed) return {target:'plugins',name:'累计报告失败',value:p.reportFailed,
    detail:'查看插件启动以来的报告失败',tone:'notice'}
  const issues = p.unavailable + p.busy
  if (issues) return {target:'plugins',name:'累计授权异常',value:issues,
    detail:'查看插件启动以来的调用失败与名额不足',tone:'notice'}
}

// Reuse the dashboard's node grouping and the access log's failure rules.
// Error totals since startup do not necessarily have matching recent logs.
export function dashboardLinks(m:GatewayMetrics, excluded:number, recentErrors:number) {
  const links:DashboardLink[] = []
  if (recentErrors) links.push({target:'logs',name:'近期错误',value:recentErrors,
    detail:'查看最近 100 条访问记录中的错误',tone:'error'})
  if (excluded) links.push({target:'nodes',name:'已摘除',value:excluded,
    detail:'查看当前已摘除的上游节点',tone:'notice'})
  const plugin = m.plugins && pluginLink(m.plugins)
  if (plugin) links.push(plugin)
  const active = m.sessions?.reduce((n,row) => n + row.active,0)
  if (active) links.push({target:'sessions',name:'活跃会话',value:active,detail:'按协议查看活跃会话'})
  if (m.llm?.activeStreams) links.push({target:'streams',name:'推理流',value:m.llm.activeStreams,
    detail:'查看全部 LLM 服务的活动流'})
  if (m.rssBytes > 0) links.push({target:'process',name:'内存',value:m.rssBytes,detail:'查看网关进程常驻内存'})
  return links
}
