import type { Context, Session } from './types'

export class ApiError extends Error {
  constructor(public status: number, message: string) { super(message) }
}

export function createClient(expired: () => void) {
  const key = 'gatepine.session'
  let token = sessionStorage.getItem(key) ?? ''
  function identify(session?: Session) {
    token = session?.token ?? ''
    if (token) sessionStorage.setItem(key, token)
    else sessionStorage.removeItem(key)
  }

  const api: Context['api'] = async (path, method = 'GET', body?) => {
    const session = token
    const headers: Record<string,string> = { Accept: 'application/json' }
    if (body !== undefined) headers['Content-Type'] = 'application/json'
    if (session) headers.Authorization = 'Bearer ' + session

    let response: Response
    try {
      response = await fetch('/admin/v1' + path, {
        method, headers,
        body: body === undefined ? undefined : JSON.stringify(body),
        // Only the short-lived OIDC handoff needs the HttpOnly return cookie.
        credentials: path === '/oidc/exchange' && method === 'POST' ? 'same-origin' : 'omit',
        cache: 'no-store',
        redirect: 'error',
        signal: AbortSignal.timeout(path === '/publish' || path === '/rollback' ? 60000 : 20000),
      })
    } catch {
      throw new ApiError(0, method === 'GET' ? '管理接口连接失败，请检查网关状态。' : '未收到响应，请先确认操作结果再重试。')
    }
    function ensureCurrent() {
      if (session !== token) throw new ApiError(401, '登录会话已更换')
    }
    ensureCurrent()
    if (response.status === 401 && session) {
      identify()
      expired()
      throw new ApiError(401, '会话已过期，请重新登录。')
    }
    if (!response.ok) {
      const detail = await response.json().catch(() => null)
      ensureCurrent()
      throw new ApiError(response.status, detail?.error || detail?.message || '管理接口返回错误 ' + response.status)
    }
    if (response.status === 204) return
    const result = await response.json()
    // The session may expire while a large configuration is still arriving.
    ensureCurrent()
    return result
  }
  return { api, identify, hasSession: () => Boolean(token) }
}
