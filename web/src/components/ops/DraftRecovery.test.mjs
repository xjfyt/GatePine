import assert from 'node:assert/strict'
import test from 'node:test'
import { copyLimit, exportCopy, ownsDraft, pauseDraft, readCopy, reconcileDraft } from './DraftRecovery.ts'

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


test('explicit recovery copies include both config versions but no credentials or transient context', async()=>{
  const copy = exportCopy({...draft,token:'never',extra:'session-secret'})
  const payload = JSON.parse(await copy.text())
  assert.deepEqual(payload.baseline,config)
  assert.deepEqual(payload.content,JSON.parse(draft.content))
  assert.equal(Object.hasOwn(payload,'token'),false)
  assert.equal(Object.hasOwn(payload,'extra'),false)
  assert.deepEqual(await readCopy(copy,site,user),draft)
  for (const patch of [{role:'viewer'},{role:'operator'},{username:'bob'},{draftOwnerId:'other'}]) {
    await assert.rejects(readCopy(copy,site,{...user,...patch}))
  }
  await assert.rejects(readCopy(copy,'https://another.local',user))
})

test('invalid recovery files never replace the live draft or read past the byte limit', async()=>{
  const payload = JSON.parse(await exportCopy(draft).text())
  for (const patch of [{revision:-1},{revision:0.5},{content:null},{format:'other'}]) {
    await assert.rejects(readCopy(new Blob([JSON.stringify({...payload,...patch})]),site,user))
  }
  await assert.rejects(readCopy(new Blob(['{invalid']),site,user))
  await assert.rejects(readCopy({size:copyLimit+1,text:()=>assert.fail()},site,user),/8 MiB/)
  assert.throws(()=>exportCopy({...draft,content:JSON.stringify('内'.repeat(Math.ceil(copyLimit/3)))}),/8 MiB/)
})
