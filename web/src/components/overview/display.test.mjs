import assert from 'node:assert/strict'
import test from 'node:test'
import { curves, percent, visibleSeries } from './display.ts'

const series = Array.from({length:60}, (_,i)=>({
  time: new Date(Date.UTC(2026, 11, 31, 1, i)).toISOString(),
  bytesIn:0, bytesOut:0, requests:0, errors:0,
}))

test('charts start with the first active minute even if the local clock differs', ()=>{
  const input={startedAt:'2026-12-31T01:56:59.999Z',uptimeSeconds:122,series}
  const shown=visibleSeries(input,Date.UTC(2027,0,1))
  assert.deepEqual(shown,series.slice(56))
  assert.equal(shown.length,4)
  assert.deepEqual(visibleSeries({...input,startedAt:series.at(-1).time,uptimeSeconds:0}),series.slice(-1))
  assert.deepEqual(visibleSeries({...input,startedAt:'2026-12-30T01:00:00Z',uptimeSeconds:86400}),series)
})

test('an earlier measurement is preserved with legacy or inconsistent clocks', ()=>{
  const sampled=series.map((p,i)=>({...p,requests:i===45?3:0}))
  assert.deepEqual(visibleSeries({series:sampled,uptimeSeconds:5},0),sampled.slice(45))
})

test('isolated latency samples remain dots with no interpolated idle minute', ()=>{
  const parts=curves([2,null,5,null,1,3],10)
  assert.equal(parts.length,3)
  assert.equal(parts[0].dot.top,'80%')
  assert.equal(parts[1].dot.top,'50%')
  assert.equal(parts[2].dot,null)
  assert.equal(curves([2],5)[0].dot.left,'50%')
  assert.equal(percent(0,0),'—')
})
