import assert from 'node:assert/strict'
import test from 'node:test'
import { byPressure, callerRows, gauges, serviceRows, utilization } from './limits.ts'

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

test('caller pressure ranks by the busiest limit, preserving actual overage and optional fields', () => {
  const base = {policy:'a',consumer:'plain',rpm:10,windowRequests:8,requests:8,rejected:0}
  const rows = callerRows([
    base, {...base,consumer:'parallel',active:2,maxConcurrency:2,windowTokens:0,tpm:0},
    {...base,consumer:'model',active:1,maxConcurrency:3,windowTokens:120,tpm:100,tokenRejected:1},
  ])
  assert.deepEqual(byPressure(rows,'').map(row=>row.id), ['model','parallel','plain'])
  assert.deepEqual(gauges(rows[0]), [{name:'请求',used:8,limit:10}])
  assert.deepEqual(gauges(rows[1]).map(g=>g.name), ['请求','并发'])
  assert.deepEqual(gauges(rows[2]).map(utilization), [.8,1/3,1.2])
  const [delayed] = callerRows([{...base,windowTokens:0,tpm:0,lateUsage:1}])
  assert.deepEqual(gauges(delayed).at(-1), {name:'Token',used:0,limit:0})
})
