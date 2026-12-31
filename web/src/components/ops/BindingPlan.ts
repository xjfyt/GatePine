import type { Config, Context, Policy, Preview, Route } from '../../types'

type Rules = Pick<typeof import('./PolicyRules'), 'aggregatePolicyIssue'|'authConflict'|'pluginConflict'|'policyOrigins'|'corsConflict'>
export type Mode = 'append' | 'remove'
export const bindingLimit = 16
type Change = {
  route:Route; before:string[]; after:string[]; skip:string[]
  conflict:string; status:'blocked'|'changed'|'skipped'
}

// A site is a listener + host. Link AI deployments and gray releases to real
// service names and notes without copying their credentials into search terms.
export function routeOptions(config:Config) {
  const http = new Set(config.listeners.filter(l=>['http','https'].includes(l.protocol)).map(l=>l.id))
  const services = new Map(config.services.map(s=>[s.id,s.note]))
  const deployments = new Map<string,string[]>()
  for (const t of config.aiTargets ?? []) {
    const terms = deployments.get(t.routeId) ?? []
    terms.push(t.id,t.alias,t.serviceId,services.get(t.serviceId) ?? '')
    deployments.set(t.routeId,terms)
  }
  return config.routes.filter(r=>http.has(r.listenerId)).map(route=>{
    const { id, listenerId, note, host, pathPrefix, serviceId, canaryServiceId } = route
    const terms = [id,listenerId,note,`${host || '*'}${pathPrefix}`,serviceId,services.get(serviceId),
      canaryServiceId,services.get(canaryServiceId ?? ''),...(deployments.get(id) ?? [])]
    if (route.aggregate) {
      terms.push('JSON 聚合')
      for (const s of route.aggregate.sources) terms.push(s.name,s.path,s.serviceId,services.get(s.serviceId))
    }
    return {route, terms:terms.filter((term):term is string=>!!term)}
  })
}

export function togglePage(ids:ReadonlySet<string>, page:readonly {route:Route}[], checked:boolean) {
  const next = new Set(ids)
  for (const {route} of page) {
    if (checked) next.add(route.id)
    else next.delete(route.id)
  }
  return next
}

function chainError(route:Route, ids:string[], policies:Map<string,Policy>, rules:Rules) {
  if (ids.length > bindingLimit) return '超过每条路由 16 项策略的上限'
  if (new Set(ids).size !== ids.length) return '同一策略重复绑定'
  let key:Policy|undefined, cors:Policy|undefined, plugin:Policy|undefined
  for (const id of ids) {
    const p = policies.get(id)
    if (!p) return '找不到策略 '+id
    if (route.action==='aggregate') {
      const issue = rules.aggregatePolicyIssue(p, route.aggregate?.timeoutMs)
      if (issue) return id+' · '+issue
    }
    if (p.apiKeyEnv || p.consumers?.length) {
      if (key && rules.authConflict(p,key)) return `${key.id} 与 ${id} 的业务鉴权冲突`
      key = p
    }
    if (p.plugin) {
      if (plugin && rules.pluginConflict(p,plugin)) return `${plugin.id} 与 ${id} 不能同时绑定插件`
      if (route.action==='ai' && p.plugin.credential==='bearer') return `AI 路由不能向 ${id} 的插件转交 Bearer`
      plugin = p
    }
    if (rules.policyOrigins(p).length) {
      if (cors && rules.corsConflict(p,cors)) return `${cors.id} 与 ${id} 的跨域规则不同`
      cors = p
    }
  }
  if (route.affinity?.source==='consumer' && !key?.consumers?.length)
    return '按调用方保持节点时必须保留一项含业务调用方的策略'
  if (route.action==='aggregate' && !key) return 'JSON 聚合路由必须保留 API Key 或业务调用方'
  return route.action==='ai' && !key ? 'AI 路由必须保留 API Key 或业务调用方' : ''
}

function impact(id:string) {
  return {id, before:0, after:0, outside:0}
}

export function bindingPlan(config:Config, ids:readonly string[], targets:ReadonlySet<string>, mode:Mode, rules:Rules) {
  const policies = new Map(config.policies.map(p=>[p.id,p]))
  const counts = new Map(ids.map(id=>[id,impact(id)]))
  if (!ids.length || ids.length>bindingLimit || counts.size!==ids.length || !targets.size)
    throw Error('请选择 1 至 16 项不同的策略和至少一条路由。')
  if (policies.size!==config.policies.length || ids.some(id=>!policies.has(id)))
    throw Error('策略标识重复或已变更，请重新选择。')
  const http = new Set(config.listeners.filter(l=>['http','https'].includes(l.protocol)).map(l=>l.id))
  const found = new Set<string>()
  const rows:Change[] = []
  let blocked = 0, changed = 0, skipped = 0, edits = 0
  // Walk the draft once. Unselected routes keep their references, including
  // all routing conditions and any fields added by newer gateways.
  const routes = config.routes.map(route=>{
    const selected = targets.has(route.id)
    for (const id of route.policyIds) {
      const count = counts.get(id)
      if (!count) continue
      count.before++
      if (!selected) { count.outside++; count.after++ }
    }
    if (!selected) return route
    if (!http.has(route.listenerId) || found.has(route.id))
      throw Error('路由标识重复或监听器已变更，请重新选择。')
    found.add(route.id)
    const before = route.policyIds
    const append = mode==='append'
    const skip = ids.filter(id=>before.includes(id)===append)
    const after = append ? [...before,...ids.filter(id=>!before.includes(id))] : before.filter(id=>!counts.has(id))
    for (const id of after) {
      const count = counts.get(id)
      if (count) count.after++
    }
    const conflict = chainError(route,after,policies,rules)
    const delta = Math.abs(after.length-before.length)
    const status = conflict ? 'blocked' : delta ? 'changed' : 'skipped'
    if (conflict) blocked++
    else if (delta) changed++
    skipped += skip.length
    edits += delta
    rows.push({route, before, after, skip, conflict, status})
    return delta ? {...route,policyIds:after} : route
  })
  if (found.size!==targets.size) throw Error('所选路由已变更，请重新选择。')
  return {routes, rows, counts:[...counts.values()], blocked, changed, skipped, edits}
}

export function reviewBindings(ctx:Context, ids:readonly string[], targets:ReadonlySet<string>, mode:Mode, rules:Rules) {
  const {config,revision,username,role,draftOwnerId} = ctx
  if (role!=='admin' && role!=='operator') throw Error('当前账户没有批量修改权限。')
  const initial = JSON.stringify(config)
  const report = bindingPlan(config,ids,targets,mode,rules)
  const active = () => ctx.config===config && ctx.revision===revision && ctx.username===username &&
    ctx.role===role && ctx.draftOwnerId===draftOwnerId && JSON.stringify(ctx.config)===initial
  async function save(mounted:()=>boolean) {
    if (report.blocked || !report.changed) throw Error('请先处理冲突并确认有实际变更。')
    if (!mounted() || !active()) throw Error('草案或账户已变化，请重新预览。')
    // Validate a parallel candidate. Never replace unrelated fields with the
    // server's normalized response. A later publication checks the base again.
    const result = await ctx.api<Preview>('/preview','POST',{baseRevision:revision,config:{...config,routes:report.routes}})
    if (!mounted() || !active()) throw Error('草案或账户已变化，请重新预览。')
    if (!Array.isArray(result?.changes) || !Array.isArray(result?.warnings))
      throw Error('未收到完整校验结果，草案保持原样。')
    config.routes = report.routes
    return result.warnings.length
  }
  return {...report,save}
}
