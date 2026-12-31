import test from 'node:test'
import assert from 'node:assert/strict'
import { minuteLatency, sessionDuration, visibleSeries } from './display.ts'
import { failed, filterLogs, grpcLabel, rollouts, similarScope } from './logFilter.ts'
import { advice } from './diagnosis.ts'

test('HTTP P95 does not borrow TCP durations or fill empty minutes with zeroes', () => {
  const point = {requests:10,p95Ms:60000,httpSamples:0,httpP95Ms:0}
  assert.equal(minuteLatency(point,true),null)
  assert.equal(minuteLatency({...point,httpSamples:2},true),0)
  assert.equal(minuteLatency({...point,httpSamples:2,httpP95Ms:80},true),80)
  assert.equal(minuteLatency({...point,httpSamples:2,httpP95Ms:undefined},true),null)
  assert.equal(minuteLatency({requests:1,p95Ms:455},true),null)
  assert.equal(minuteLatency(point,false),60000)
  assert.equal(minuteLatency({...point,requests:0},false),null)
  const series = [{bytesOut:8192,requests:0},{requests:0},{requests:0}]
  assert.deepEqual(visibleSeries({series,uptimeSeconds:5},10000),series)
})

test('session durations distinguish active-only rows and short samples from multi-day tunnels', () => {
  assert.equal(sessionDuration(0,0),'—')
  assert.equal(sessionDuration(0,1),'0 ms')
  assert.equal(sessionDuration(.5,1),'500 μs')
  assert.equal(sessionDuration(1000,1),'1 s')
  assert.equal(sessionDuration(90000,2),'1.5 min')
  assert.equal(sessionDuration(3600000,1),'1 h')
  assert.equal(sessionDuration(172800000,1),'2 天')
})

const rpc = {route:'payments',service:'green',revision:5,method:'POST',status:200,reason:'upstream',upstream:'localhost:4321',durationMs:40}
const ok = {...rpc,grpcStatus:'0'}
const unavailable = {...rpc,grpcStatus:'14'}
const local = {...rpc,status:503,reason:'no_healthy',grpcStatus:'14',upstream:''}
const special = ['cancelled','missing','invalid'].map(grpcStatus => ({...rpc,grpcStatus}))
const logs = [ok,unavailable,local,...special,rpc]
const find = filters => filterLogs(logs,new Map(),{query:'',minimumMs:0,status:'all',method:'',slowestFirst:false,...filters})

test('gRPC outcomes and gateway status classes are independent, composable filters', () => {
  assert.equal(failed(rpc),false)
  assert.equal(failed(ok),false)
  assert.equal(failed({...ok,status:204}),true)
  assert.equal(failed({...ok,status:500}),true)
  assert.equal(failed(unavailable),true)
  assert.deepEqual(find({grpcStatus:'all'}),logs.slice(0,-1))
  assert.deepEqual(find({grpcStatus:'all',status:'error'}),[unavailable,local,...special])
  assert.deepEqual(find({grpcStatus:'14',status:'5'}),[local])
  assert.deepEqual(find({grpcStatus:'14',status:'2'}),[unavailable])
  assert.deepEqual(find({grpcStatus:'0'}),[ok])
  assert.deepEqual(find({grpcStatus:'1'}),[])
  assert.deepEqual(find({grpcStatus:'missing'}),[special[1]])
  assert.deepEqual(find({query:'grpc 14'}),[unavailable,local])
  assert.deepEqual(find({query:'服务不可用',withUpstream:true}),[unavailable])
  assert.deepEqual(find(similarScope(unavailable)),[unavailable])
  assert.deepEqual(find({status:'2'}),[ok,unavailable,...special,rpc])
})

test('status labels and advice distinguish transport cancellation, malformed status and application errors', () => {
  for (let code=0; code<=16; code++) {
    assert.match(grpcLabel(String(code)),/^\d+ · [\p{Script=Han}]+$/u)
    assert.equal(failed({...rpc,grpcStatus:String(code)}),code!==0)
  }
  assert.equal(grpcLabel('constructor'),'constructor')
  assert.equal(grpcLabel('14',true),'14')
  assert.equal(grpcLabel('invalid',true),'状态无效')
  assert.notEqual(grpcLabel('1'),grpcLabel('cancelled'))
  assert.match(advice(unavailable),/gRPC 调用失败/)
  assert.match(advice(local),/没有可用节点/)
  assert.match(advice(special[0]),/客户端/)
  assert.match(advice(special[1]),/未取得/)
  assert.match(advice(special[2]),/格式或位置/)
})

test('canary rates include gRPC errors once per upstream call', () => {
  const route = {id:'payments',action:'proxy',serviceId:'blue',canaryServiceId:'green',canaryPercent:10}
  assert.deepEqual(rollouts(logs,[route],5)[0].canary,{service:'green',requests:6,errors:4})
})
