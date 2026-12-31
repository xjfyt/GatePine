import assert from 'node:assert/strict'
import test from 'node:test'
import { dashboardLinks } from './dashboard.ts'
import { failed } from './logFilter.ts'
import { nodeSummary } from './poolPressure.ts'

const plugins = {concurrencyLimit:64,inFlight:0,reportCapacity:256,reportPending:0,reportFailed:0,
  denied:100,reportRetries:3,unavailable:0,busy:0}
const list = (m, health=[], logs=[]) =>
  dashboardLinks(m,nodeSummary(health).excluded,logs.filter(failed).length)

test('idle and legacy snapshots cannot manufacture warnings or a memory reading',()=>{
  assert.deepEqual(list({errors:90,plugins,rssBytes:0}),[])
  assert.deepEqual(list({llm:{requests:90,activeStreams:0},sessions:[{completed:10,active:0}]}),[])
  assert.deepEqual(list({rssBytes:24576}).map(x=>[x.target,x.value]),[['process',24576]])
})

test('recent errors include failed RPCs and maintenance does not add an excluded node',()=>{
  const logs = [{status:200,grpcStatus:'14'},{status:200,grpcStatus:'0'},{status:503},{status:302}]
  const nodes = [{healthy:false,drain:true},{healthy:true},{healthy:false}]
  const entries = list({errors:95,rssBytes:4096},nodes,logs)
  assert.deepEqual(entries.map(x=>[x.target,x.value]),[['logs',2],['nodes',1],['process',4096]])
  assert.equal(entries.filter(x=>x.tone==='error').length,1)
})

test('sessions and model streams stay separate from completed totals and physical connections',()=>{
  const m = {connections:{active:90},sessions:[{active:1,completed:100},{active:2,completed:8}],
    llm:{activeStreams:10,streams:80}}
  assert.deepEqual(list(m).map(x=>[x.target,x.value]),[['sessions',3],['streams',10]])
})

test('only one plugin link is shown and current saturation wins over historical counters',()=>{
  const history = {...plugins,unavailable:2,busy:1}
  const reports = {...history,reportFailed:4}
  assert.deepEqual(list({plugins:history}).map(x=>[x.target,x.value]),[['plugins',3]])
  assert.deepEqual(list({plugins:reports}).map(x=>[x.name,x.value]),[['累计报告失败',4]])
  for (const full of [{inFlight:64},{reportPending:256}]) {
    const entries=list({plugins:{...reports,...full}})
    assert.equal(entries.length,1)
    assert.equal(entries[0].name,'插件名额已满')
    assert.equal(entries[0].value,undefined)
  }
  assert.deepEqual(list({plugins:{...plugins,concurrencyLimit:0,reportCapacity:0}}),[])
})
