import type { Config, Context, PluginMetrics, Revision } from '../../types'

export const authorizations = {
  allowed: '放行', denied: '插件拒绝', rejected: '本机输入拒绝',
  busy: '容量不足', offline: '插件离线', unavailable: '不可用',
}
export const reports = { acknowledged: '已确认', failed: '未确认' }

interface PluginSample extends Omit<PluginMetrics, 'concurrencyLimit' | 'reportCapacity'> {
  id: string
  configured: boolean
  sampled: boolean
  lastAuthorization: keyof typeof authorizations | null
  lastAuthorizationAt: string | null
  lastReport: keyof typeof reports | null
  lastReportAt: string | null
}
interface Snapshot {
  enabled: boolean
  revision: number
  capacity: number
  evictions: number
  rows: PluginSample[]
}
interface Binding { policy: string; routes: string[] }
export interface Entry { id: string; bindings?: Binding[]; sample?: PluginSample }

// Keep only the ID relationships needed by this view, never credentials or paths.
function bindings(config: Config) {
  const byPlugin = new Map<string, Binding[]>()
  const byPolicy = new Map<string, Binding>()
  for (const policy of config.policies) {
    if (!policy.plugin) continue
    const id = policy.plugin.id
    const item: Binding = { policy:policy.id, routes:[] }
    if (!byPlugin.has(id)) byPlugin.set(id, [])
    byPlugin.get(id)!.push(item)
    byPolicy.set(policy.id, item)
  }
  for (const route of config.routes) {
    for (const id of route.policyIds) byPolicy.get(id)?.routes.push(route.id)
  }
  return byPlugin
}

export function draftEntries(config: Config): Entry[] {
  const draft = bindings(config)
  return Array.from(draft.keys()).sort().map(id => ({ id, bindings:draft.get(id) }))
}

export async function readPlugins(ctx: Context, closed: () => boolean) {
  const { enabled, revision, capacity, evictions, rows } = await ctx.api<Snapshot>('/metrics/plugins')
  if (closed()) return
  const readAt = new Date().toISOString()
  let notice = ''
  let live: Map<string, Binding[]> | undefined
  if (rows.some(row => row.configured)) {
    // The editable config is an exact mirror of the published version only while clean.
    if (!ctx.dirty && ctx.revision === revision) {
      live = bindings(ctx.config)
    } else {
      try {
        const active = await ctx.api<Revision>('/config')
        if (closed()) return
        if (active.revision === revision) live = bindings(active.config)
        else notice = '读取时已切换版本，已隐藏策略和路由。请刷新核对。'
      } catch {
        notice = '无法读取生效配置，已隐藏策略和路由。请确认配置读取权限后刷新。'
      }
    }
  }
  const entries: Entry[] = rows.map(sample => ({
    id:sample.id, sample, bindings:sample.configured ? live?.get(sample.id) : undefined,
  }))
  return { enabled, revision, readAt, capacity, evictions, notice, entries,
    sampled:rows.filter(row => row.sampled).length }
}

export type Filter = 'all' | 'active' | 'removed' | 'unseen' | 'issues'

export function selectPlugins(entries: Entry[], query: string, filter: Filter) {
  const term = query.trim().toLowerCase()
  const includes = (text: string) => text.toLowerCase().includes(term)
  return entries.filter(({id, bindings, sample}) => {
    if (sample) {
      if (filter === 'active' && !sample.inFlight && !sample.reportPending) return false
      if (filter === 'removed' && sample.configured) return false
      if (filter === 'unseen' && sample.sampled) return false
      if (filter === 'issues' && !sample.unavailable && !sample.busy && !sample.reportFailed) return false
    }
    return !term || includes(id) || bindings?.some(item => includes(item.policy) || item.routes.some(includes))
  })
}
