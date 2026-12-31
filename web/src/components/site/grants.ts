import type { Context, Revision } from '../../types'
import type { Choice } from './site'

export type Grant = {
  id:string; host:string; listenerId:string; createdBy:string; createdAt:string; expiresAt:string
}
export type GrantList = {revision:number;grants:Grant[]}
export type Catalog = GrantList & {choices:Choice[]}
export const grantLimit = 64

export function checkList(value:GrantList) {
  const ids = new Set<string>()
  if (!Number.isSafeInteger(value.revision) || value.revision<0 ||
      !Array.isArray(value.grants) || value.grants.length>grantLimit)
    throw new Error('无法核对临时授权列表。')
  for (const item of value.grants) {
    if (!/^[a-f0-9]{32}$/.test(item.id) || ids.has(item.id) || !item.host || !item.listenerId ||
        !item.createdBy || !(Date.parse(item.createdAt)<Date.parse(item.expiresAt)))
      throw new Error('临时授权信息不完整。')
    ids.add(item.id)
  }
  return value
}

// A draft can be ahead of, or behind, the published view. Never reload the
// editor to obtain this picker. Accept only a matching pair of revisions.
export async function catalog(api:Context['api'], choices:typeof import('./site').siteChoices, previous?:Catalog):Promise<Catalog> {
  let list = checkList(await api<GrantList>('/site-grants'))
  if (previous && previous.revision===list.revision) return {...list,choices:previous.choices}
  const active = await api<Revision>('/config')
  if (!active.ready) throw new Error('请先激活已发布配置。')
  if (active.revision!==list.revision) list = checkList(await api<GrantList>('/site-grants'))
  if (active.revision!==list.revision) throw new Error('配置正在切换，请重新读取已发布版本。')
  return {...list,choices:choices(active.config)}
}

export function scope(choice:Choice, baseRevision:number) {
  const {listenerId,host} = choice
  return {baseRevision,listenerId,host}
}

export function verifyGrant(list:GrantList, grant:Grant, choice:Choice, revision:number, issuer:string) {
  const live = checkList(list).grants.find(row=>row.id===grant.id)
  if (!live || list.revision!==revision || live.listenerId!==choice.listenerId ||
      live.host!==choice.host || live.createdBy!==issuer || live.expiresAt!==grant.expiresAt)
    throw new Error('授权状态已变化，请重新核对列表。')
  return live
}
