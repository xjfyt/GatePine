import assert from 'node:assert/strict'
import test from 'node:test'
import { ownsDraft, pauseDraft, reconcileDraft } from './DraftRecovery.ts'

const site = 'https://gateway.local'
const user = { username:'alice', role:'admin', draftOwnerId:'account', token:'unused-session' }
const config = { services:[{ id:'jobs' }], listeners:[], routes:[], policies:[], certificates:[] }
const revision = { revision:3, config }
const draft = pauseDraft(site, user, revision, { ...config, services:[{ id:'edited' }] })

test('draft owner must match instance, principal and role after local reauthentication', () => {
  assert.equal(ownsDraft(draft, site, user), true)
  assert.equal(ownsDraft(draft, 'https://elsewhere.local', user), false)
  for (const patch of [{ username:'bob' }, { draftOwnerId:'recreated' }, { role:'viewer' },
    { role:'operator' }, { draftOwnerId:undefined }]) {
    assert.equal(ownsDraft(draft, site, { ...user, ...patch }), false)
  }
  assert.equal(pauseDraft(site, { ...user, role:'viewer' }, revision, config), undefined)
  assert.equal(pauseDraft(site, { ...user, draftOwnerId:undefined }, revision, config), undefined)
  assert.equal(JSON.stringify(draft).includes(user.token), false)
})

test('only restore an unchanged baseline, preserving stale content for explicit export', () => {
  assert.equal(reconcileDraft(draft, revision), 'restore')
  assert.equal(reconcileDraft(draft, { ...revision, revision:4 }), 'conflict')
  assert.equal(reconcileDraft(draft, { ...revision, config:{ ...config, services:[] } }), 'conflict')
  const applied = JSON.parse(draft.content)
  assert.equal(reconcileDraft(draft, { revision:4, config:applied }), 'published')
  applied.services[0].id = 'new-edit'
  assert.equal(JSON.parse(draft.content).services[0].id, 'edited')
})
