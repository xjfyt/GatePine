import type { AiDecision, AiTargetMetrics, LlmCounters } from '../../types'

const reasons:Record<string,string> = {
  capability:'能力不符', unsupported:'请求参数不兼容', credentials:'供应商凭据不可用',
  concurrency:'并发已满', rpm:'分钟请求已满', tpm:'分钟 Token 已满',
  cooldown:'冷却中', changed:'配置已变化', service_busy:'服务满载', no_healthy:'没有可用节点',
  provider_response:'上游响应', provider_error:'上游错误', transport_error:'传输失败',
}

export function decisionLabel(event:AiDecision['events'][number]) {
  const title = Object.hasOwn(reasons,event.reason) ? reasons[event.reason] : '其他'
  const status = event.status == null ? '' : ' ' + event.status
  const cooldown = event.cooldownSeconds ? ' · 冷却 ' + event.cooldownSeconds + ' 秒' : ''
  return title + status + cooldown
}

export function refusals(stats?:AiTargetMetrics) {
  if (!stats) return []
  const counts = stats.limitedReasons
  return [
    {label:'并发上限',count:counts?.concurrency},
    {label:'分钟请求',count:counts?.rpm},
    {label:'分钟 Token',count:counts?.tpm},
    {label:'冷却中',count:counts?.cooldown},
    {label:'服务满载',count:stats.serviceBusy},
    {label:'无可用节点',count:stats.noHealthy},
  ].filter((entry):entry is {label:string;count:number} => entry.count != null && entry.count > 0)
    .sort((a,b) => b.count-a.count)
}

// Active streams have no final usage. Aggregate counts, not the mean of
// per-deployment percentages. Legacy snapshots lack this denominator.
export function coverage(rows:AiTargetMetrics[]) {
  if (rows.some(m => m.usageUnknown == null)) return undefined
  const known = rows.reduce((sum,m) => sum+m.usageSamples,0)
  const unknown = rows.reduce((sum,m) => sum+(m.usageUnknown ?? 0),0)
  return known + unknown ? {known,unknown,total:known+unknown} : undefined
}

export function streamEnds(m:LlmCounters) {
  if (!m.streams || m.completedStreams == null || m.cancelledStreams == null || m.failedStreams == null) return []
  return [
    {label:'正常',count:m.completedStreams,color:'#2969e8'},
    {label:'取消',count:m.cancelledStreams,color:'#d28a36'},
    {label:'失败',count:m.failedStreams,color:'#c03c47'},
  ].map(row => ({...row,width:row.count/m.streams*100+'%'}))
}

export function durationRows(m:LlmCounters) {
  const rows = []
  if (m.firstContentSamples && m.firstContentMs != null) rows.push({
    label:'首字',mean:m.firstContentMs,samples:m.firstContentSamples,
    median:m.firstContentP50Ms,tail:m.firstContentP95Ms,
  })
  if (m.durationP50Ms != null || m.durationP95Ms != null) rows.push({
    label:'总时长',mean:null,samples:m.requests,median:m.durationP50Ms,tail:m.durationP95Ms,
  })
  return rows
}
