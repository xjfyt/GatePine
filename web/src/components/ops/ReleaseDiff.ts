import type { Config } from '../../types'

// These counts describe the selected snapshot, not a proposed publish or a
// rollback. The server still decides whether any rollback can be applied.
const resources = {
  listeners:'监听器', services:'服务', routes:'路由', certificates:'证书', policies:'策略', aiTargets:'AI 目标',
} satisfies Record<keyof Config,string>
type Resource = { id:string; note?:string }
type Change = 'added' | 'removed' | 'modified' | 'same'
export type CompareItem = Resource & { change:Change; fields?:string[] }
const labels = new Map([
  ['trustedProxies','可信代理'], ['maxInFlight','服务并发上限'], ['responseIdleMs','响应体空闲超时'],
  ['requestId','生成请求 ID'], ['consumers','业务调用方'], ['apiKeyEnv','API Key 环境变量'],
  ['aggregate','JSON 聚合'], ['aggregatePaths','聚合许可'], ['endpoints','上游节点'], ['protocol','协议'],
  ['allowIps','IP 白名单'], ['denyIps','IP 黑名单'], ['timeoutMs','总超时'], ['attemptTimeoutMs','单次超时'],
])
export function fieldLabel(key:string) {
  return labels.get(key) ?? key
}

// Header maps and other objects can arrive in different key orders. Arrays
// remain ordered, e.g. endpoint preference and the sequence of route policies.
function equal(a:unknown,b:unknown):boolean {
  if (a===b) return true
  if (!a || !b || typeof a!=='object' || typeof b!=='object') return false
  if (Array.isArray(a)) return Array.isArray(b) && a.length===b.length && a.every((item,i)=>equal(item,b[i]))
  if (Array.isArray(b)) return false
  const other = b as Record<string,unknown>
  return Object.keys(a).length===Object.keys(other).length &&
    Object.entries(a).every(([k,v])=>Object.hasOwn(other,k) && equal(v,other[k]))
}

export function compareItems(base:Resource[], selected:Resource[]) {
  const before = new Map(base.map(item=>[item.id,item]))
  const after = new Map(selected.map(item=>[item.id,item]))
  const items:CompareItem[]=[]
  const counts = { added:0, removed:0, modified:0, same:0 }
  const append = ({id,note}:Resource,change:Change,fields?:string[]) => {
    items.push({id,note,change,fields})
    counts[change]++
  }
  const order = base.filter(item=>after.has(item.id))
  let cursor=0
  let reordered=false
  for (const item of selected) {
    const previous = before.get(item.id)
    if (!previous) {append(item,'added'); continue}
    if (order[cursor++]?.id!==item.id) reordered=true
    const keys = new Set([...Object.keys(previous),...Object.keys(item)])
    const fields = [...keys].filter(key=>!equal(Reflect.get(previous,key),Reflect.get(item,key)))
    append(item,fields.length ? 'modified' : 'same',fields.length ? fields : undefined)
  }
  for (const item of base) if (!after.has(item.id)) append(item,'removed')
  return { counts, items, reordered, total:selected.length }
}

export function compareConfigs(base:Config,selected:Config) {
  return (Object.keys(resources) as (keyof Config)[]).map(key=>({
    key, label:resources[key], ...compareItems(base[key] ?? [], selected[key] ?? []),
  })).filter(row=>row.items.length)
}

// Use both snapshots. Revoking a path and moving its last reader in one
// draft must still show which route used to rely on that service.
export function aggregateImpact(base:Config, selected:Config) {
  const before = new Map(base.routes.filter(r=>r.aggregate).map(r=>[r.id,r]))
  const after = new Map(selected.routes.filter(r=>r.aggregate).map(r=>[r.id,r]))
  if (!before.size && !after.size) return []
  const changes = (key:'services'|'policies'|'listeners'|'certificates') => {
    const result = new Map<string,string>()
    for (const item of compareItems(base[key] ?? [],selected[key] ?? []).items) {
      if (item.change==='same') continue
      const fields = item.fields?.filter(field=>field!=='note').map(fieldLabel).join('、')
      if (item.change==='modified' && !fields) continue
      result.set(item.id, resources[key]+' '+item.id+(fields ? '（'+fields+'）' : ''))
    }
    return result
  }
  const services = changes('services'), policies = changes('policies'), listeners = changes('listeners')
  const certs = changes('certificates')
  if (certs.size) {
    const affected = new Map<string,Set<string>>()
    for (const config of [base,selected]) for (const listener of config.listeners) {
      for (const id of listener.certificateIds ?? []) {
        if (!certs.has(id)) continue
        if (!affected.has(listener.id)) affected.set(listener.id,new Set())
        affected.get(listener.id)!.add(id)
      }
    }
    for (const [id,ids] of affected)
      listeners.set(id,(listeners.get(id) ?? '监听器 '+id)+' · 证书 '+[...ids].join('、'))
  }
  const rows = []
  for (const id of new Set([...after.keys(), ...before.keys()])) {
    const old = before.get(id), next = after.get(id)
    const refs = new Set<string>()
    for (const route of [old,next]) {
      if (!route?.aggregate) continue
      for (const {serviceId} of route.aggregate.sources) if (services.has(serviceId)) refs.add(services.get(serviceId)!)
      for (const key of route.policyIds) if (policies.has(key)) refs.add(policies.get(key)!)
      if (listeners.has(route.listenerId)) refs.add(listeners.get(route.listenerId)!)
    }
    const changed = !old || !next || !equal({...old,note:''},{...next,note:''})
    if (!changed && !refs.size) continue
    const action = !old ? '新增聚合' : !next ? '移除聚合' : changed ? '修改路由' : '关联变更'
    const prior = equal(old?.aggregate,next?.aggregate) ? undefined : old?.aggregate
    rows.push({id, action, refs:[...refs], before:prior, after:next?.aggregate})
  }
  return rows
}
