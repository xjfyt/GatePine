import type { Config } from '../../types'

export const labels = {
  listeners:'监听器', services:'服务', routes:'路由', certificates:'证书', policies:'策略', aiTargets:'AI 部署',
} satisfies Record<keyof Config,string>
type Group = keyof Config
type Row = { id:string } & Record<string,unknown>
type Table = Map<string,Row>
const groups = Object.keys(labels) as Group[]
const record = (value:unknown):value is Record<string,unknown> => !!value && typeof value==='object' && !Array.isArray(value)
const field = (row:Row,k:string) => Object.hasOwn(row,k) ? row[k] : undefined
const valid = (v:unknown):v is string => typeof v==='string' && /^[a-zA-Z0-9._-]{1,64}$/.test(v) && v!=='.' && v!=='..'
const resource = (group:Group,id:string) => labels[group]+' · '+id
export type Choice = 'draft' | 'live'
export interface Change {
  key:string
  resource:string
  field?:string
  base:unknown
  draft:unknown
  live:unknown
  side:Choice|'both'|'conflict'
}

function checkValue(value:unknown, depth=0) {
  if (depth>12 || (typeof value==='number' && !Number.isSafeInteger(value))) {
    throw new Error('配置层级或数值超出支持范围，请手动核对。')
  }
  if (value && typeof value==='object') {
    for (const child of Object.values(value)) checkValue(child,depth+1)
  }
}

// Check the structural boundary before diffing any imported data. The gateway
// still validates every field of the resulting candidate during preview.
export function index(config:Config) {
  if (!record(config) || Object.keys(config).some(key=>!Object.hasOwn(labels,key))) {
    throw new Error('配置包含无法识别的资源类别，无法安全合并。')
  }
  checkValue(config)
  const tables = new Map<Group,Table>()
  for (const group of groups) {
    const items = group==='aiTargets' && config[group]===undefined ? [] : config[group]
    if (!Array.isArray(items)) throw new Error('配置缺少'+labels[group]+'列表。')
    const table:Table = new Map()
    for (const row of items) {
      if (!record(row) || !valid(row.id) || table.has(row.id)) {
        throw new Error(labels[group]+'标识无效或重复，无法安全合并。')
      }
      table.set(row.id,row as Row)
    }
    tables.set(group,table)
  }
  return tables
}

export function equal(a:unknown,b:unknown):boolean {
  if (a===b) return true
  if (Array.isArray(a)) return Array.isArray(b) && a.length===b.length && a.every((v,i)=>equal(v,b[i]))
  return record(a) && record(b) && Object.keys(a).length===Object.keys(b).length &&
    Object.keys(a).every(k=>Object.hasOwn(b,k) && equal(a[k],b[k]))
}

// Preserve the chosen order. Insert IDs unique to the other list immediately
// before their next surviving anchor. Never drop an item to resolve a tie.
function extend(primary:string[],other:string[]) {
  const seen = new Set(primary)
  const before = new Map<string,string[]>()
  let pending:string[] = []
  for (const id of other) {
    if (!seen.has(id)) pending.push(id)
    else if (pending.length) { before.set(id,pending); pending=[] }
  }
  return primary.flatMap(id=>(before.get(id)??[]).concat(id)).concat(pending)
}

function references(group:Group,row:Row,services:Table) {
  const result:string[] = []
  function link(group:Group,id:unknown) {
    if (!valid(id)) throw new Error('资源引用格式不正确，请返回检查草案。')
    result.push(resource(group,id))
  }
  function many(group:Group,ids:unknown) {
    if (ids===undefined) return
    if (!Array.isArray(ids)) throw new Error('资源引用列表格式不正确，请返回检查草案。')
    for (const id of ids) link(group,id)
  }
  if (group==='listeners') many('certificates',row.certificateIds)
  if (group==='routes') {
    link('listeners',row.listenerId)
    if (row.serviceId) link('services',row.serviceId)
    if (row.canaryServiceId) link('services',row.canaryServiceId)
    if (row.action==='aggregate' || row.aggregate!==undefined) {
      if (row.action!=='aggregate' || !record(row.aggregate) || !Array.isArray(row.aggregate.sources))
        throw new Error('路由 '+row.id+' 的聚合设置与动作不符，请返回检查草案。')
      for (const source of row.aggregate.sources) {
        if (!record(source) || !valid(source.serviceId) || typeof source.path!=='string')
          throw new Error('路由 '+row.id+' 的聚合来源格式不正确，请返回检查草案。')
        link('services',source.serviceId)
        const service = services.get(source.serviceId)
        if (service && (!Array.isArray(service.aggregatePaths) || !service.aggregatePaths.includes(source.path)))
          throw new Error('聚合路由 '+row.id+' 引用的服务 '+source.serviceId+' 未许可路径 '+source.path+'。请调整选择或返回修改。')
      }
    }
    many('policies',row.policyIds)
  }
  if (group==='aiTargets') {
    link('routes',row.routeId)
    link('services',row.serviceId)
  }
  return result
}

function inspect(tables:Map<Group,Table>,draft:Set<string>,live:Set<string>) {
  const dependents = new Map<string,Set<string>>()
  const present = new Set<string>()
  const review:string[] = []
  for (const [group,rows] of tables) {
    for (const [id,row] of rows) {
      const key = resource(group,id)
      present.add(key)
      for (const target of references(group,row,tables.get('services')!)) {
        if (!dependents.has(target)) dependents.set(target,new Set())
        dependents.get(target)!.add(key)
      }
    }
  }
  for (const [key,owners] of dependents) {
    if (!present.has(key)) throw new Error([...owners][0]+' 仍引用缺失的'+key+'。请调整选择或返回修改。')
    if (!draft.has(key) && !live.has(key)) continue
    for (const owner of owners) {
      if (owners.size>1 || draft.has(key) && live.has(owner) || live.has(key) && draft.has(owner)) {
        review.push(owner+' → '+key)
      }
    }
  }
  return review
}

export function compare(base:Config,draft:Config,live:Config) {
  const b = index(base), d = index(draft), l = index(live)
  return function resolve(choices:ReadonlyMap<string,Choice>) {
    const tables = new Map<Group,Table>()
    const changes:Change[] = []
    const conflicts:Change[] = []
    const touched = { draft:new Set<string>(), live:new Set<string>() }
    const decide = <T>(resource:string, field:string|undefined, base:T,draft:T,live:T,order=false):T => {
      const localChanged = !equal(base,draft), remoteChanged = !equal(base,live)
      if (!localChanged && !remoteChanged) return live
      if (localChanged) touched.draft.add(resource)
      if (remoteChanged) touched.live.add(resource)
      const side = !localChanged ? 'live' : !remoteChanged ? 'draft' : equal(draft,live) ? 'both' : 'conflict'
      // Deletion choices may change both candidate orders. A previous order
      // decision must never be reused for a different list of resources.
      const key = JSON.stringify(order?[resource,field,draft,live]:[resource,field])
      const entry:Change = {key,resource,field,base,draft,live,side}
      if (side==='conflict') {
        conflicts.push(entry)
        return choices.get(key)==='draft' ? draft : live
      }
      changes.push(entry)
      return side==='draft' ? draft : live
    }
    for (const group of groups) {
      const old = b.get(group)!, local = d.get(group)!, remote = l.get(group)!
      const rows:Table = new Map()
      for (const id of new Set([...old.keys(),...remote.keys(),...local.keys()])) {
        const a = old.get(id), m = local.get(id), r = remote.get(id)
        const label = resource(group,id)
        if (!a || !m || !r) {
          const row = decide(label,undefined,a,m,r)
          if (row) rows.set(id,row)
        } else {
          // Objects such as headers and ordered arrays such as policyIds are
          // atomic. Do not silently combine two partially edited credentials.
          const entries:[string,unknown][] = []
          for (const k of new Set([...Object.keys(r),...Object.keys(m),...Object.keys(a)])) {
            const value = decide(label,k,field(a,k),field(m,k),field(r,k))
            if (value!==undefined) entries.push([k,value])
          }
          rows.set(id,Object.fromEntries(entries) as Row)
        }
      }
      const keep = (table:Table)=>[...table.keys()].filter(id=>rows.has(id))
      const previous = keep(old), mine = keep(local), theirs = keep(remote)
      const count = conflicts.length+changes.length
      let order:string[]
      if (equal(mine,theirs)) order = theirs
      else if (equal(theirs,previous)) order = extend(mine,theirs)
      else if (equal(mine,previous)) order = extend(theirs,mine)
      else order = decide(labels[group],'顺序',previous,extend(mine,theirs),extend(theirs,mine),true)
      if (order.length!==rows.size) throw new Error('资源顺序无法确认，已停止合并。')
      if (count===conflicts.length+changes.length && !equal(previous,order.filter(id=>old.has(id)))) {
        changes.push({key:group,resource:labels[group],field:'顺序',base:previous,draft:mine,live:theirs,
          side:equal(mine,theirs)?'both':equal(theirs,previous)?'draft':'live'})
      }
      tables.set(group,new Map(order.map(id=>[id,rows.get(id)!])))
    }
    const unresolved = conflicts.filter(entry=>choices.get(entry.key)!=='draft' && choices.get(entry.key)!=='live').length
    let review:string[] = [], problem = ''
    if (!unresolved) {
      try { review = inspect(tables,touched.draft,touched.live) }
      catch (err) { problem = (err as Error).message }
    }
    const config = unresolved || problem ? undefined : Object.fromEntries([...tables]
      .filter(([group,rows])=>group!=='aiTargets' || rows.size>0)
      .map(([group,rows])=>[group,[...rows.values()]])) as unknown as Config
    return { conflicts, changes, unresolved, review, config, problem }
  }
}
