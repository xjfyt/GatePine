import type { Role } from '../../types'

export const purposes = { mcp:'MCP', skill:'Skill', automation:'自动化' }
export type Purpose = keyof typeof purposes
export const levels: Role[] = ['viewer','operator','admin']
export const permissions = [
  { id:'metrics:read', label:'读取运行指标', help:'含访问日志和 Prometheus 指标', role:'viewer' },
  { id:'config:read', label:'读取配置', help:'含版本、证书状态、预览和路由试算', role:'viewer' },
  { id:'audit:read', label:'读取审计记录', help:'查看发布与身份操作记录', role:'viewer' },
  { id:'config:write', label:'发布与回滚', help:'变更生效后会返回配置', role:'operator' },
  { id:'certificates:write', label:'导入证书', help:'上传证书链和私钥', role:'admin' },
] as const
export type Scope = typeof permissions[number]['id']

export interface AccessKey {
  id:string
  name:string
  owner:string
  kind:Purpose
  role:Role
  scopes:Scope[]
  createdAt:string
  expiresAt:string
  lastUsedAt:string|null
  useCount:number
}

export type Task = { action:'new'|'help' } | { action:'rotate'|'revoke'|'details'; key:AccessKey }

export function scopeName(scope:Scope) {
  return permissions.find(item => item.id === scope)?.label ?? scope
}

export function permitted(role:Role, scope:Scope) {
  return permissions.some(item => item.id === scope && levels.indexOf(role) >= levels.indexOf(item.role))
}
