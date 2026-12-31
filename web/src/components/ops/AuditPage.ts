import { ref, shallowRef } from 'vue'

export type Source = 'config' | 'identity'
export type Category = 'config' | 'certificate' | 'user' | 'key' | 'denied'
export type AuditFilter = {
  source: Source | ''
  category: Category | ''
  q: string
  actor: string
  action: string
  from: string
  until: string
  limit: number
}
export function emptyFilter(identities = false): AuditFilter {
  return { source: identities ? 'identity' : '', category:'', q:'', actor:'', action:'', from:'', until:'', limit:20 }
}

const actions: Record<Category, Record<string,string>> = {
  config:{ publish:'发布配置' },
  certificate:{ 'certificate.import':'导入证书' },
  key:{
    'token.create':'签发访问密钥', 'token.rotate':'轮换访问密钥', 'token.revoke':'撤销访问密钥',
    'token.site.grant':'签发站点查看权限', 'token.site.revoke':'撤销站点查看权限',
  },
  user:{
    'user.save':'保存账号', 'user.remove':'删除账号', 'user.role':'变更角色', 'user.disable':'停用账号', 'user.enable':'启用账号',
    'oidc.login':'单点登录', 'oidc.provision':'自动创建成员', 'oidc.bind':'绑定身份', 'oidc.unbind':'解除绑定',
    login:'登录', logout:'退出登录', bootstrap:'初始化管理员',
  },
  denied:{ 'login.denied':'登录失败', 'oidc.denied':'单点登录失败' },
}
export const sources: Record<Category,Source> = {
  config:'config', certificate:'config', user:'identity', key:'identity', denied:'identity',
}

export function actionLabels({source,category}: AuditFilter) {
  const labels = new Map<string,string>()
  for (const key of Object.keys(actions) as Category[]) {
    if (source && sources[key] !== source) continue
    if (category && category !== key && !(category === 'user' && key === 'denied')) continue
    for (const [code,label] of Object.entries(actions[key])) labels.set(code,label)
  }
  return labels
}

// Reject gaps such as a local clock skipping from 01:59 to 03:00.
// Date alone would silently carry a nonexistent 02:30 forward to 03:30.
function utc(value:string) {
  const date = new Date(value)
  const local = new Date(date.getTime() - date.getTimezoneOffset()*60_000)
  if (!/^\d{4}-\d\d-\d\dT\d\d:\d\d$/.test(value) || !Number.isFinite(local.getTime()) ||
      local.toISOString().slice(0,16)!==value) throw Error('请选择有效的本地时间，精确到分钟。')
  return date.toISOString()
}

export function auditPath(filter:AuditFilter, cursor?:string) {
  const { source, category, action, limit } = filter
  const actor = filter.actor.trim()
  const q = filter.q.trim()
  if (/\p{Cc}/u.test(filter.q) || /\p{Cc}/u.test(filter.actor)) throw Error('关键词和操作者不能含有控制字符。')
  if (q.length>256 || Array.from(q).length>128) throw Error('关键词最多 128 个字符。')
  if (new TextEncoder().encode(actor).length>512) throw Error('操作者最多 512 个字节。')
  const from = filter.from && utc(filter.from)
  const until = filter.until && utc(filter.until)
  if (from && until && Date.parse(from)>=Date.parse(until)) throw Error('结束时间必须晚于起始时间。')
  const params = new URLSearchParams({limit:String(limit)})
  for (const [key,value] of Object.entries({source, category, action, actor, q, from, until, cursor})) {
    if (value) params.set(key,value)
  }
  return '/audit/page?' + params
}

export interface AuditEntry {
  id:string
  source:Source
  actor:string
  action:string
  detail:string
  createdAt:string
}
export interface AuditPage {
  items:AuditEntry[]
  cursor:string
  nextCursor:string|null
}

const historyLimit = 32
type Position = { number:number; first:string; previous:string[] }
type Slice = Position & AuditPage
export type Move = 'next' | 'previous' | 'first'

function accepts(result:AuditPage, filter:AuditFilter) {
  return Array.isArray(result.items) && result.items.length<=filter.limit &&
    typeof result.cursor==='string' && result.cursor.length>0 &&
    (result.nextCursor===null || (typeof result.nextCursor==='string' && result.nextCursor.length>0)) &&
    result.items.every(row=>
      (row.source==='identity' || row.source==='config') && (!filter.source || row.source===filter.source) &&
      [row.id,row.actor,row.action,row.detail,row.createdAt].every(value=>typeof value==='string'))
}

// Keep the active rows only. A failed page transition leaves its source cursor
// usable. Unmounted pages and superseded queries cannot mutate the next view.
export function auditReader(request:(path:string)=>Promise<AuditPage>) {
  const page = shallowRef<Slice>()
  const loading = ref(false)
  const failed = ref('')
  let generation = 0
  let criteria: AuditFilter
  let pending: ReturnType<typeof setTimeout> | undefined

  function cancel() {
    generation++
    clearTimeout(pending)
    page.value = undefined
    loading.value = false
    failed.value = ''
  }
  async function load(position:Position, cursor?:string) {
    const ticket = ++generation
    loading.value = true
    failed.value = ''
    try {
      const result = await request(auditPath(criteria,cursor))
      if (ticket!==generation) return
      if (!accepts(result,criteria)) {
        throw Error('审计记录与查询范围不符，请刷新后重试。')
      }
      page.value = {...result, ...position, first:position.first || result.cursor}
    } catch (error) {
      if (ticket!==generation) return
      const status = (error as {status?:number})?.status
      if (status===409 || status===403 || status===401) page.value = undefined
      failed.value = status===409 ? '本次查询已失效，请刷新后重新查看。' :
        error instanceof Error ? error.message : '无法读取审计记录，请稍后重试。'
    } finally {
      if (ticket===generation) loading.value = false
    }
  }
  function refresh(filter:AuditFilter, delay=0) {
    cancel()
    criteria = {...filter}
    const start = ()=>load({number:1,first:'',previous:[]})
    if (!delay) return start()
    loading.value = true
    pending = setTimeout(start,delay)
  }
  function move(direction:Move) {
    const current = page.value
    if (!current || loading.value) return
    const { first, previous, number, cursor, nextCursor } = current
    if (direction==='first' && number>1) return load({first,number:1,previous:[]},first)
    if (direction==='previous' && previous.length) {
      return load({first,number:number-1,previous:previous.slice(0,-1)},previous.at(-1))
    }
    if (direction==='next' && nextCursor) {
      return load({first,number:number+1,previous:[...previous,cursor].slice(-historyLimit)},nextCursor)
    }
  }
  return { page, loading, failed, refresh, move, cancel }
}
