import type { Role } from '../../types'

export interface Provider {
  issuer: string
  label: string
  loginUrl: string
}

export interface Account {
  username: string
  role: Role
  disabled: boolean
  hasPassword?: boolean
  oidcSubject?: string
  oidcIssuer?: string
}

export type UserAction = 'add'|'edit'|'delete'|'toggle'

export const descriptions = {
  admin: '管理网关与证书。账号、绑定和访问密钥仅限管理员登录会话操作。',
  operator: '可编辑、发布和回滚配置，不能导入证书或管理成员。',
  viewer: '可查看配置、日志和审计，不能发布或回滚。',
}

export function method(user: Account, provider?: Provider) {
  const bound = !!user.oidcSubject
  const invalid = bound && (!provider || user.oidcIssuer !== provider.issuer)
  const password = user.hasPassword !== false
  if (!bound) return { label: password ? '本地密码' : '未配置', warning: !password }
  if (invalid) return { label: password ? '本地密码 · SSO 不可用' : 'SSO 不可用', warning: true }
  return { label: password ? '本地密码 + SSO' : '单点登录', warning: false }
}
