import assert from 'node:assert/strict'
import test from 'node:test'
import { byPressure, callerRows, serviceRows, utilization } from './limits.ts'

test('idle-only protection shows activity without inventing a concurrency cap', () => {
  const idle = { service:'stream', inFlight:8, maxInFlight:0, responseIdleMs:5000, idleTimeouts:3, rejected:0 }
  const rows = serviceRows([idle, {...idle,service:'ignored',responseIdleMs:0}])
  assert.equal(rows.length,1)
  assert.equal(rows[0].used,8)
  assert.equal(rows[0].timeouts,3)
  assert.equal(utilization(rows[0]),0)
  assert.deepEqual(serviceRows([]),[])
})

test('full services come first, including after their cap drops below current usage', () => {
  const normal = { service:'web', inFlight:1, maxInFlight:4, responseIdleMs:0, idleTimeouts:0, rejected:6 }
  const rows = serviceRows([normal, {...normal,service:'api',inFlight:5,rejected:0}, {...normal, service:'app',rejected:8}])
  const ranked = byPressure(rows,'')
  assert.equal(utilization(ranked[0]),1.25)
  assert.deepEqual(ranked.map(r=>r.id),['api','app','web'])
  assert.deepEqual(byPressure(rows,' Ap ').map(r=>r.id),['api','app'])
  assert.deepEqual(rows.map(r=>r.id),['web','api','app'])
})

test('caller quotas are distinct across policies and do not conflate cumulative requests and current window', () => {
  const standard = { policy:'standard',consumer:'tester',rpm:20,windowRequests:10,requests:300,rejected:2 }
  const rows = callerRows([standard,{...standard,policy:'internal',rpm:0}])
  const found = byPressure(rows,'Tester')
  assert.equal(found.length,2)
  assert.equal(found[0].requests,300)
  assert.equal(found[0].used,10)
  assert.equal(utilization(found[0]),0.5)
  assert.equal(utilization(found[1]),0)
  assert.deepEqual(byPressure(rows,'Internal'),[rows[1]])
  assert.deepEqual(byPressure(rows,'missing'),[])
})
