import assert from 'node:assert/strict'
import test from 'node:test'
import { nodeSummary, poolWindow, samplePools } from './poolPressure.ts'

function metrics(time, created=20, evicted=5, startedAt='A') {
  return {
    startedAt, uptimeSeconds:time,
    upstreamPools:{ registered:created-evicted, created, evicted, capacity:256, reactors:2,
      idleLimit:32, reserveCapacity:256, reserveInUse:6 },
  }
}

test('pool window reports a weighted rate per minute, with time-scaled bars', () => {
  const first = samplePools([], metrics(5))
  assert.equal(poolWindow(first), undefined)
  const history = [metrics(15,23,7),metrics(45,26,7),metrics(65,30,8)].reduce(samplePools, first)
  const window = poolWindow(history)
  assert.equal(window.elapsed, 60)
  assert.equal(window.created, 10)
  assert.equal(window.evicted, 3)
  assert.equal(window.rate, 3)
  assert.equal(window.peak, 12)
  assert.deepEqual(window.bars, [
    {x:0,width:1000/60,rate:12,height:100},
    {x:4000/60,width:2000/60,rate:3,height:25},
  ])
  assert.equal(first.length, 1)
})

test('a second observation in the same second replaces the first without inventing a rate', () => {
  const same = [metrics(10),metrics(10,30,6)].reduce(samplePools, [])
  assert.equal(same.length, 1)
  assert.equal(poolWindow(same), undefined)
  const quiet = poolWindow(samplePools(same,metrics(40,31,6)))
  assert.equal(quiet.created, 1)
  assert.equal(quiet.rate, 0)
  assert.deepEqual(quiet.bars, [])
})

test('startup changes and counter rollbacks reset the baseline, a missing field clears history', () => {
  const previous = samplePools([], metrics(50))
  for (const m of [metrics(51,21,6,'B'),metrics(49),metrics(51,19),metrics(51,20,4)]) {
    const reset = samplePools(previous, m)
    assert.equal(reset.length, 1)
    assert.equal(poolWindow(reset), undefined)
  }
  for (const invalid of [{}, metrics(NaN), metrics(60,Number.MAX_SAFE_INTEGER+1), metrics(60,20,-1)]) {
    assert.deepEqual(samplePools(previous, invalid), [])
  }
})

test('pool metrics retain only the 64 newest samples from the last five minutes', () => {
  const recent = Array.from({length:500},(_,i)=>metrics(i)).reduce(samplePools, [])
  assert.equal(recent.length, 64)
  assert.equal(recent[0].time, 436)
  const sparse = [metrics(1),metrics(2),metrics(302)].reduce(samplePools, [])
  assert.equal(poolWindow(sparse).elapsed, 300)
  assert.equal(samplePools(sparse,metrics(603)).length, 1)
  assert.deepEqual(Object.keys(sparse[0]).sort(), ['created','evicted','start','time'])
})

test('maintenance is distinct from both health exclusions and schedulable nodes', () => {
  const good = {healthy:true}, failed = {healthy:false}
  const pending = {healthy:true,drain:true,inFlight:4}, stopped = {healthy:false,drain:true,inFlight:0}
  assert.deepEqual(nodeSummary([good,pending,failed,stopped]), {
    rows:[failed,pending,stopped,good], serving:1, draining:2, excluded:1,
  })
})
