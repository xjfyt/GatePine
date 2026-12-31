import type { InjectionKey } from 'vue'
import type { LogEntry } from '../../types'

type Sample = Pick<LogEntry,'requestId'|'revision'|'route'>
export type RequestFocus = Sample & { revision:number }

// Pass identifiers, never the caller's entire metrics snapshot. A request ID
// fragment or an endpoint on its own cannot identify a historical request.
export function identify({ requestId, revision, route }:Sample):RequestFocus | undefined {
  if (!route || !revision || !Number.isSafeInteger(revision) || revision < 1) return
  return { requestId:requestId || undefined, revision, route }
}

export function matchesRequest(logs:readonly LogEntry[], focus:RequestFocus) {
  if (!focus.requestId) return []
  return logs.filter(row => row.requestId === focus.requestId &&
    row.revision === focus.revision && row.route === focus.route)
}

export function createRequestNavigation(openLogs:()=>void, refresh:()=>Promise<void>) {
  let pending:RequestFocus | undefined
  return {
    open(row:Sample) {
      pending = identify(row)
      openLogs()
    },
    take() {
      const request = pending
      pending = undefined
      return request
    },
    clear() { pending = undefined },
    refresh,
  }
}

export const requestNavigation:InjectionKey<ReturnType<typeof createRequestNavigation>> = Symbol('requestNavigation')
