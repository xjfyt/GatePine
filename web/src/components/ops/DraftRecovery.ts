import type { Config, Identity, Revision } from '../../types'

export interface DraftIdentity extends Identity {
  draftOwnerId?:string
}

// One detached config snapshot per tab. Never copy the session, form fields,
// file inputs, key material or any other part of the reactive control context.
export interface PausedDraft {
  origin:string
  username:string
  owner:string
  role:'operator'|'admin'
  revision:number
  baseline:string
  content:string
}

export function pauseDraft(origin:string, identity:DraftIdentity, current:Revision, edited:Config):PausedDraft|undefined {
  const { username, role, draftOwnerId } = identity
  if (!draftOwnerId || !username || (role !== 'admin' && role !== 'operator')) return
  return {
    origin, username, owner:draftOwnerId, role,
    revision:current.revision, baseline:JSON.stringify(current.config), content:JSON.stringify(edited),
  }
}

export function ownsDraft(draft:PausedDraft, origin:string, id:DraftIdentity) {
  return draft.origin === origin && draft.username === id.username
    && draft.role === id.role && draft.owner === id.draftOwnerId
}

// A restored database may have reused a revision number. Treat even an
// unexpected baseline change at the same revision as a conflict requiring review.
export function reconcileDraft(draft:PausedDraft, current:Revision) {
  const live = JSON.stringify(current.config)
  if (live === draft.content) return 'published'
  if (draft.revision === current.revision && draft.baseline === live) return 'restore'
  return 'conflict'
}

export const copyLimit = 8*1024*1024
const format = 'gatepine.draft/1'

// The envelope is a plaintext document, not a credential. Only explicit user
// downloads leave this tab, and importing it never changes the current session.
export function exportCopy(draft:PausedDraft) {
  const { origin, username, owner, role, revision, baseline, content } = draft
  const blob = new Blob([JSON.stringify({format,origin,username,owner,role,revision,
    baseline:JSON.parse(baseline),content:JSON.parse(content)})],{type:'application/json'})
  if (blob.size>copyLimit) throw new Error('恢复副本超过 8 MiB，请改用普通导出。')
  return blob
}

export async function readCopy(file:Blob,origin:string,identity:DraftIdentity) {
  if (file.size>copyLimit) throw new Error('恢复副本不能超过 8 MiB。')
  const invalid = new Error('无法识别恢复副本，请使用“导出恢复副本”保存的文件。')
  let data
  try { data = JSON.parse(await file.text()) }
  catch { throw invalid }
  if (data?.format!==format || !Number.isSafeInteger(data.revision) || data.revision<0 ||
    !data.baseline || !data.content || !identity.draftOwnerId || identity.role==='viewer') throw invalid
  if (!ownsDraft(data,origin,identity)) throw new Error('副本与当前来源、账号或角色不符。')
  try {
    const draft = pauseDraft(origin,identity,{revision:data.revision,config:data.baseline},data.content)
    if (draft) return draft
  } catch { /* Reject pathological nesting before trying to compare it. */ }
  throw invalid
}
