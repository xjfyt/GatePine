import assert from 'node:assert/strict'
import test from 'node:test'
import { createRequestNavigation, identify, matchesRequest } from './requestFocus.ts'

const sample = { requestId:'target', route:'checkout', revision:3 }

test('a link transfers only identifying fields, scoped to one app and one visit', async () => {
  let opened = 0, refreshed = 0
  const nav = createRequestNavigation(() => opened++, async () => refreshed++)
  const other = createRequestNavigation(() => {}, async () => {})
  const row = { ...sample, events:[{id:'private'}], upstream:'omitted' }
  nav.open(row)
  row.route = 'changed'
  assert.equal(opened,1)
  assert.equal(other.take(),undefined)
  assert.deepEqual(nav.take(),sample)
  assert.equal(nav.take(),undefined)
  await nav.refresh()
  assert.equal(refreshed,1)
})

test('later navigation replaces a pending request, leaving or signing out erases it', () => {
  const nav = createRequestNavigation(() => {}, async () => {})
  nav.open(sample)
  nav.open({...sample,revision:4})
  assert.equal(nav.take().revision,4)
  nav.open(sample)
  nav.clear()
  assert.equal(nav.take(),undefined)
  nav.open(sample)
  nav.open({...sample,revision:0})
  assert.equal(nav.take(),undefined)
})

test('only exact case-sensitive IDs with identical route and revision can match', () => {
  const exact = {...sample, status:200}
  const logs = [
    {...sample,revision:2}, {...sample,route:'other'}, {...sample,requestId:'TARGET'},
    {...sample,requestId:'target-2'}, {...sample,requestId:'targe'}, {...sample,revision:'3'},
    {...sample,requestId:undefined}, exact,
  ]
  const focus = identify(sample)
  assert.deepEqual(matchesRequest(logs,focus),[exact])
  assert.equal(matchesRequest(logs.slice(0,-1),focus).length,0)
  const duplicate = {...sample,status:499}
  assert.deepEqual(matchesRequest([exact,duplicate],focus),[exact,duplicate])
})

test('a missing request ID only supplies filter hints and cannot match another untagged row', () => {
  for (const requestId of [undefined,'',null]) {
    const focus = identify({...sample,requestId})
    assert.deepEqual(focus,{...sample,requestId:undefined})
    assert.deepEqual(matchesRequest([focus,sample],focus),[])
  }
  for (const revision of [undefined,0,-1,NaN,1.5,Number.MAX_SAFE_INTEGER+1,'2'])
    assert.equal(identify({...sample,revision}),undefined)
  assert.equal(identify({...sample,route:''}),undefined)
})
