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
// unexpected baseline change at the same revision as an export-only conflict.
export function reconcileDraft(draft:PausedDraft, current:Revision) {
  const live = JSON.stringify(current.config)
  if (live === draft.content) return 'published'
  if (draft.revision === current.revision && draft.baseline === live) return 'restore'
  return 'conflict'
}
