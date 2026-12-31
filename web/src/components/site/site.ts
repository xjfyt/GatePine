import type { Config } from '../../types'

export interface Site {
  host:string
  protocol:'http'|'https'
  port:number
  routes:{total:number; proxy:number; static:number; redirect:number; aggregate:number; exactPath:number; canary:number}
  certificate:null | {notBefore:string; notAfter:string; validNow:boolean}
  checkedAt:string
}

export type Choice = Pick<Site,'host'|'protocol'|'port'> & { listenerId:string }
export const lifetimes = [5,15,30,60]
export const siteToken = /^gp_site_[a-f0-9]{64}$/
export const sitePath = '/site-view'
const kinds = ['proxy','static','redirect','aggregate'] as const

function hostname(raw:string) {
  if (/[^A-Za-z0-9.-]/.test(raw)) return ''
  const name = raw.toLowerCase().replace(/\.$/,'')
  if (!name || name.length>253 || /(^|\.)(?:\d+|0x[0-9a-f]*)$/.test(name)) return ''
  return name.split('.').every(label=>/^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$/.test(label)) ? name : ''
}

// Only picker labels come from the published configuration. A single AI
// or unfamiliar action excludes the entire exact name on that listener.
export function siteChoices(config:Config):Choice[] {
  const listeners = new Map(config.listeners.map(item=>[item.id,item]))
  const candidates = new Map<string, Choice|null>()
  for (const route of config.routes) {
    const entry = listeners.get(route.listenerId)
    if (!entry || (entry.protocol!=='http' && entry.protocol!=='https')) continue
    const host = hostname(route.host)
    if (!host) continue
    const key = entry.id+'/'+host
    if (!kinds.some(k=>k===route.action)) candidates.set(key,null)
    else if (!candidates.has(key))
      candidates.set(key,{listenerId:entry.id,host,protocol:entry.protocol,port:entry.port})
  }
  return [...candidates.values()].filter((choice):choice is Choice=>!!choice)
    .sort((a,b)=>a.host.localeCompare(b.host) || a.port-b.port || a.listenerId.localeCompare(b.listenerId))
}

const timestamp = (value:string) => typeof value==='string' && Number.isFinite(Date.parse(value))
const invalid = () => new Error('站点摘要无效，请重新读取。')

// Materialize only the fields the visitor can see. Never use a plan or
// an earlier response to fill in missing fields.
export function project(value:Site, expected?:Choice):Site {
  const { host,protocol,port,routes,certificate,checkedAt } = value
  if (!host || host!==hostname(host) || !['http','https'].includes(protocol) ||
      !Number.isInteger(port) || port<1 || port>65535 || !timestamp(checkedAt)) throw invalid()
  if (expected && (expected.host!==host || expected.port!==port || expected.protocol!==protocol)) throw invalid()
  const { total,proxy,static:files,redirect,aggregate,exactPath,canary } = routes
  if (![total,proxy,files,redirect,aggregate,exactPath,canary].every(n=>Number.isInteger(n) && n>=0 && n<=total)
    || !total || total>32768 || total!==proxy+files+redirect+aggregate) throw invalid()
  let window:Site['certificate'] = null
  if (protocol==='https' && certificate===null) throw invalid()
  if (certificate!==null) {
    if (protocol!=='https' || !timestamp(certificate.notBefore) || !timestamp(certificate.notAfter) ||
        typeof certificate.validNow!=='boolean') throw invalid()
    const { notBefore,notAfter,validNow } = certificate
    window = {notBefore,notAfter,validNow}
  }
  return {host,protocol,port,checkedAt,certificate:window,
    routes:{total,proxy,static:files,redirect,aggregate,exactPath,canary}}
}

export function remaining(expiresAt:string, checkedAt:string) {
  if (!timestamp(expiresAt) || !timestamp(checkedAt)) throw invalid()
  return Math.max(0,Math.min(3600000,Date.parse(expiresAt)-Date.parse(checkedAt)))
}

const formatter = new Intl.DateTimeFormat('zh-CN',{
  year:'numeric',month:'2-digit',day:'2-digit',hour:'2-digit',minute:'2-digit',second:'2-digit',hourCycle:'h23',
})
export const localTime = (stamp:string) => formatter.format(new Date(stamp))

export type Visitor =
  | {phase:'input'; message:string}
  | {phase:'pending'}
  | {phase:'ready'; site:Site; expiresAt:string}

// The reusable token is confined to this closure and the outbound header.
// The view only receives a bounded summary and display state.
export function siteReader(show:(view:Visitor)=>void, request = fetch, clock = ()=>performance.now()) {
  let key = '', serial = 0, deadline = 0
  let inflight:AbortController|undefined
  let timer:ReturnType<typeof setTimeout>|undefined
  const expired = '查看时间已结束，请向管理员申请新凭证。'
  function stop() {
    serial++
    clearTimeout(timer)
    inflight?.abort()
    inflight = undefined
  }
  function clear(message='') {
    stop()
    key = ''
    deadline = 0
    show({phase:'input',message})
  }
  async function read(input?:string) {
    stop()
    const ticket = serial
    const started = clock()
    if (input!==undefined) {
      key = input.trim()
      deadline = Infinity
    }
    if (!siteToken.test(key)) return clear('请粘贴完整的临时站点凭证。')
    if (deadline<=started) return clear(expired)
    show({phase:'pending'})
    inflight = new AbortController()
    timer = setTimeout(()=>{
      if (ticket===serial) clear(clock()>=deadline ? expired : '读取超时，请重新输入凭证。')
    }, Math.min(15000,deadline-started))
    try {
      const response = await request('/admin/v1/site-status',{
        method:'GET', credentials:'omit', cache:'no-store', redirect:'error', referrerPolicy:'no-referrer',
        headers:{Accept:'application/json',Authorization:'Bearer '+key},signal:inflight.signal,
      })
      if (ticket!==serial) return
      if (!response.ok) return clear(response.status===401
        ? '凭证无效或已失效，请联系管理员。' : '暂时无法查看，请稍后重新输入凭证。')
      const result = await response.json()
      if (ticket!==serial) return
      const site = project(result.site)
      // Use the server's remaining lifetime, charge transit time and never
      // extend a credential when refreshing a previously displayed summary.
      deadline = Math.min(deadline, started+remaining(result.expiresAt,site.checkedAt))
      const left = deadline-clock()
      if (left<=0) return clear(expired)
      clearTimeout(timer)
      inflight = undefined
      timer = setTimeout(()=>{if (ticket===serial) clear(expired)},left)
      show({phase:'ready',site,expiresAt:result.expiresAt})
    } catch {
      if (ticket===serial) clear('读取站点摘要失败，请重新输入凭证。')
    }
  }
  return {clear,read}
}
