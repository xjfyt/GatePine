import assert from 'node:assert/strict'
import test from 'node:test'
import { checked, hourlyPlot, kinds, selection, spans, summarize, utc, windows } from './Hourly.ts'
import { axisStep } from './chart.ts'
import { curves } from './display.ts'

const zero = {requests:0,errors:0,bytesIn:0,bytesOut:0,httpSamples:0,httpAvgMs:null,httpP95Ms:null,httpP99Ms:null}
const idle = {state:'complete',time:'2026-12-31T22:00:00.000Z',observedMinutes:60,completeMinutes:60,summary:zero}
const gap = {state:'missing',time:'2026-12-31T23:00:00.000Z',observedMinutes:0,completeMinutes:0,summary:null}
const traffic = {...idle,time:'2027-01-01T00:00:00.000Z',summary:{...zero,bytesOut:4096}}
const partial = {time:'2027-01-01T01:00:00.000Z',state:'partial',observedMinutes:16,completeMinutes:14,
  summary:{...zero,requests:4,errors:1,bytesIn:8192,bytesOut:4096,httpSamples:4,httpAvgMs:0,httpP95Ms:0,httpP99Ms:0}}
const series = [idle,gap,traffic,partial]
const report = {enabled:true,status:'ready',retentionHours:4,updatedAt:'2027-01-01T01:16:39.000Z',
  droppedMinutes:0,clockSkews:0,writeFailures:0,series}

test('history ranges never exceed retention or repeat their upper bound',()=>{
  assert.deepEqual(windows(1),[1])
  assert.deepEqual(windows(24),[24])
  assert.deepEqual(windows(48),[24,48])
  assert.deepEqual(windows(168),[24,168])
  assert.deepEqual(windows(744),[24,168,744])
})

test('hour starts stay in UTC across midnight, year and local timezone boundaries',()=>{
  assert.equal(utc(idle.time),'2026-12-31 22:00')
  assert.equal(utc('2027-01-01T08:00:00+08:00'),'2027-01-01 00:00')
  assert.equal(checked(report,4,24),true)
})

test('partial observations preserve bytes even when no request has ended',()=>{
  assert.deepEqual(summarize(series),{observed:3,complete:2,partial:1,missing:1,
    requests:4,errors:1,bytesIn:8192,bytesOut:8192,httpSamples:4})
  assert.equal(summarize([gap]).observed,0)
  assert.equal(summarize([idle]).observed,1)
  assert.equal(summarize([traffic]).bytesOut,4096)
})

test('missing hours split chart paths and idle samples remain zero',()=>{
  const points = field => series.map(row=>row.summary?.[field]??null)
  assert.deepEqual(points('requests'),[0,null,0,4])
  assert.equal(curves(points('requests'),4).length,2)
  for (const [field] of kinds['HTTP 延迟']) {
    assert.deepEqual(points(field),[null,null,null,0])
    assert.equal(curves(points(field),1)[0].dot.left,'100%')
  }
  assert.deepEqual(spans([...series,partial]),[
    {state:'complete',width:.5},{state:'missing',width:1},{state:'complete',width:1},{state:'partial',width:1.5},
  ])
  assert.deepEqual(spans([idle]),[{state:'complete',width:1}])
})

test('refresh follows the highlighted UTC hour rather than the array index',()=>{
  assert.equal(selection(series),3)
  assert.equal(selection(series.slice(0,2)),0)
  assert.equal(selection(series,gap.time),1)
  assert.equal(selection(series.slice(1),gap.time),0)
  assert.equal(selection(series.slice(2),gap.time),1)
})

test('an isolated error line keeps its color and gaps and scales by the error count alone',()=>{
  const busy = {...partial,summary:{...partial.summary,requests:15200,errors:24}}
  const rows = [idle,gap,traffic,busy]
  const both = hourlyPlot(rows,'请求量')
  const errors = hourlyPlot(rows,'请求量','errors')
  assert.equal(axisStep(both.peak,false),4000)
  assert.equal(axisStep(errors.peak,false),6)
  assert.deepEqual(errors.fields,[kinds.请求量[1]])
  assert.deepEqual(errors.values,[[0,null,0,24]])
  assert.equal(curves(errors.values[0],24).length,2)
  assert.deepEqual(hourlyPlot(rows,'请求量','requests').values,[[0,null,0,15200]])
  assert.equal(summarize(rows).requests,15200)
})

test('zero errors, bytes, missing latency and changing metric groups remain distinct',()=>{
  const quiet = hourlyPlot([idle,gap,traffic],'请求量','errors')
  assert.equal(quiet.peak,0)
  assert.deepEqual(quiet.values,[[0,null,0]])
  assert.equal(axisStep(quiet.peak,false),1)
  assert.deepEqual(hourlyPlot(series,'流量','bytesOut').values,[[0,null,4096,4096]])
  assert.deepEqual(hourlyPlot(series,'HTTP 延迟','httpP99Ms').values,[[null,null,null,0]])
  assert.deepEqual(hourlyPlot(series,'HTTP 延迟','bytesOut'),hourlyPlot(series,'HTTP 延迟'))
})

test('degraded snapshots survive with or without any prior successful write',()=>{
  for (const status of ['starting','degraded'])
    assert.equal(checked({...report,status,updatedAt:null,series:[]},4,4),true)
  assert.equal(checked({...report,status:'degraded',writeFailures:3},4,4),true)
  assert.equal(checked({...report,enabled:false},4,4),false)
  assert.equal(checked({...report,retentionHours:24},4,4),false)
  assert.equal(checked({...report,series:[]},4,4),false)
  assert.equal(checked({...report,series:[idle,traffic,gap,partial]},4,4),false)
})

test('incoherent samples, times and coverage cannot silently turn into real data',()=>{
  for (const row of [
    null,{...gap,summary:zero},{...gap,observedMinutes:1},{...gap,time:idle.time},
    {...gap,time:'2026-12-31T23:15:00Z'},{...gap,time:'bad-date'},
    {...gap,state:'complete'},{...gap,completeMinutes:1},{...gap,observedMinutes:61},
    {...idle,time:gap.time,summary:{...zero,httpP95Ms:0}},
    {...idle,time:gap.time,summary:{...zero,httpSamples:1}},
    {...idle,time:gap.time,summary:{...zero,bytesOut:-1}},
  ]) assert.equal(checked({...report,series:[idle,row,traffic,partial]},4,4),false)
})
