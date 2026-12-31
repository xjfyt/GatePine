import assert from 'node:assert/strict'
import test from 'node:test'
import { record, trace } from './process.ts'

const metrics={rssBytes:42,cpuPercent:8,connections:{active:4,limit:100}}

test('process samples have a five minute and 64 point retention limit', () => {
  let history=[]
  for(let i=0;i<80;i++) history=record(history,metrics,i*1000)
  assert.equal(history.length,64)
  assert.equal(history[0].time,16000)
  assert.equal(trace(history,'rss').peak,42)
  assert.equal(trace(history,'connections').peak,4)
  assert.equal(trace(history,'cpu').seconds,63)
  history=record(history,metrics,379000)
  assert.equal(history.length,1)
  assert.equal(trace(history,'cpu'),null)
})

test('process trends retain actual spacing and never interpolate missing samples', () => {
  let history=record([],metrics,1000)
  history=record(history,{...metrics,cpuPercent:null,rssBytes:0},2000)
  history=record(history,metrics,5000)
  assert.equal(trace(history,'cpu'),null)
  assert.equal(trace(history,'rss'),null)
  assert.equal(trace(history,'connections').points,'0,8 25,8 100,8')
  history=record(history,{...metrics,cpuPercent:0},6000)
  assert.equal(trace(history,'cpu').points,'0,8 100,96')
  assert.equal(trace(history,'rss').seconds,1)
})
