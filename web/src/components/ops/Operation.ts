import type { Config, Context, Revision } from '../../types'

type Payload = { baseRevision:number; reason:string } & ({config:Config} | {revision:number})
type Receipt = {
  status:'pending'|'unknown'|'failed'|'applied'|'superseded'
  currentRevision:number
  revision?:number
}
type Operation = { id:string; expected:number; unchanged:()=>boolean }
export type Verification = { recheck:Operation; message:string }
type Outcome =
  | { current:Revision }
  | { blocked:string }
  | Verification

export function reasonLength(reason:string) {
  // Match the server's Unicode scalar count, including non-BMP characters.
  let size = 0
  for (const _ of reason.trim()) size++
  return size
}

const changed = { blocked:'本地配置或登录身份已变化。已保留当前内容，请先核对发布历史。' }
const replaced = (a:number,b:number) => ({ blocked:'本次操作生成的 v'+a+' 已被 v'+b+' 取代。请核对发布历史。' })

// Only the initial submission can issue a write. Every recovery path is read-only.
export async function submitOperation(ctx:Context, body:Payload):Promise<Outcome> {
  const {username,role,draftOwnerId} = ctx
  const draft = JSON.stringify(ctx.config)
  const unchanged = () => username===ctx.username && role===ctx.role && draftOwnerId===ctx.draftOwnerId
    && body.baseRevision===ctx.revision && draft===JSON.stringify(ctx.config)
  if (body.baseRevision!==ctx.revision || role==='viewer'
    || ('config' in body ? draft!==JSON.stringify(body.config) : ctx.dirty)) return changed
  const size = reasonLength(body.reason)
  if (!size || size>300) throw new Error('请填写 1 至 300 字的变更原因。')
  const id = Array.from(crypto.getRandomValues(new Uint8Array(16)),b=>b.toString(16).padStart(2,'0')).join('')
  const op = {id, expected:body.baseRevision+1, unchanged}
  try {
    const current = await ctx.api<Revision>('config' in body?'/publish':'/rollback','POST',{
      ...body, reason:body.reason.trim(), operationId:id,
    })
    if (!unchanged()) return changed
    if (current?.revision===op.expected && current.config && current.ready!==false) return { current }
  } catch (err) {
    const status = (err as {status?:number})?.status
    if (status && status>=400 && status<500 && status!==408) throw err
    // Fetch can also resolve with only a partial body, or a proxy may return 5xx.
  }
  return checkOperation(ctx,op)
}

export async function checkOperation(ctx:Context, op:Operation):Promise<Outcome> {
  if (!op.unchanged()) return changed
  let receipt:Receipt
  try {
    receipt = await ctx.api<Receipt>('/operations/'+op.id)
  } catch {
    return {recheck:op,message:'无法查询操作结果。连接恢复后请重新核对。'}
  }
  if (!op.unchanged()) return changed
  if (receipt?.status==='failed') throw new Error('本次操作未提交，请检查配置后重试。')
  if (receipt?.status==='pending') return {recheck:op,message:'网关仍在处理，请稍后核对结果。'}
  if (receipt?.revision!==op.expected || !['applied','superseded'].includes(receipt.status)) {
    return {recheck:op,message:'尚未确认提交结果。请稍后重新核对，或查看发布历史。'}
  }
  if (receipt.currentRevision > op.expected) return replaced(op.expected,receipt.currentRevision)
  if (receipt.status==='applied' && receipt.currentRevision===op.expected) {
    try {
      const current = await ctx.api<Revision>('/config')
      if (!op.unchanged()) return changed
      if (current?.revision > op.expected) return replaced(op.expected,current.revision)
      if (current?.revision===op.expected && current.config && current.ready!==false) return {current}
    } catch {
      // An unavailable config must not cause a second POST.
    }
  }
  return {recheck:op,message:'已生成 v'+op.expected+'，尚未读到生效配置，请稍后核对。'}
}
