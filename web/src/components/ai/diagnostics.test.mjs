import assert from 'node:assert/strict'
import test from 'node:test'
import { coverage, decisionLabel, durationRows, refusals, streamEnds } from './diagnostics.ts'

test('coverage weights only terminal requests and does not invent usage on old gateways', () => {
  assert.equal(coverage([]), undefined)
  assert.equal(coverage([{usageSamples:2}]), undefined)
  assert.equal(coverage([{active:1,usageSamples:0,usageUnknown:0}]), undefined)
  assert.deepEqual(coverage([{usageSamples:0,usageUnknown:2}]), {known:0,unknown:2,total:2})
  assert.deepEqual(coverage([
    {usageSamples:1,usageUnknown:1,active:7},
    {usageSamples:9,usageUnknown:0,active:0},
  ]), {known:10,unknown:1,total:11})
})

test('counters separate resource pressure from upstream response statuses', () => {
  const stats = {limitedReasons:{concurrency:3,rpm:7,tpm:0,cooldown:1},noHealthy:0,serviceBusy:5}
  assert.deepEqual(refusals(), [])
  assert.deepEqual(refusals({}), [])
  assert.deepEqual(refusals(stats), [
    {label:'分钟请求',count:7}, {label:'服务满载',count:5},
    {label:'并发上限',count:3}, {label:'冷却中',count:1},
  ])
  assert.equal(decisionLabel({reason:'provider_response',status:429,cooldownSeconds:10}),'上游响应 429 · 冷却 10 秒')
  assert.equal(decisionLabel({reason:'capability'}),'能力不符')
  assert.equal(decisionLabel({reason:'foo'}),'其他')
  assert.equal(decisionLabel({reason:'__proto__'}),'其他')
})

test('stream state bars use ended streams only and require an observed breakdown', () => {
  assert.deepEqual(streamEnds({activeStreams:1,streams:0}), [])
  assert.deepEqual(streamEnds({streams:3}), [])
  const counts = {activeStreams:7,streams:10,requests:24,completedStreams:5,cancelledStreams:3,failedStreams:2}
  assert.deepEqual(streamEnds(counts).map(row => [row.label,row.count,row.width]),
    [['正常',5,'50%'],['取消',3,'30%'],['失败',2,'20%']])
})

test('first payload is never inferred from a heartbeat, absent samples or total latency', () => {
  assert.deepEqual(durationRows({firstByteMs:125,activeStreams:1}), [])
  const base = {requests:5,firstByteMs:60,firstContentSamples:0,firstContentMs:null,durationP50Ms:3000,durationP95Ms:30200}
  assert.deepEqual(durationRows(base), [{label:'总时长',mean:null,samples:5,median:3000,tail:30200}])
  const response = {...base,firstContentSamples:2,firstContentMs:0,firstContentP50Ms:0,firstContentP95Ms:0}
  assert.deepEqual(durationRows(response)[0],{label:'首字',mean:0,samples:2,median:0,tail:0})
})
