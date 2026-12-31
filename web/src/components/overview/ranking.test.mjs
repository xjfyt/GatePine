import assert from 'node:assert/strict'
import test from 'node:test'
import { label, ranked, totalTokens } from './ranking.ts'

const published = {
  routes:[{id:'orders', note:'订单入口', serviceId:'new'}],
  services:[{id:'new', note:'新服务'}],
}
const row = {requests:10, errors:1, bytesIn:2, bytesOut:8, p95Ms:5}
const metrics = {
  apis:[
    {...row,route:'orders',method:'POST',bytesIn:100},
    {...row,route:'orders',method:'GET',bytesOut:40,requests:20},
  ],
  services:[
    {...row,id:'old',errors:5,p95Ms:121},
    {...row,id:'new',requests:40},
  ],
  routes:[{id:'orders',requests:30,errors:2,bytesIn:102,bytesOut:48}],
}

test('rank independently by method, total bytes and directional traffic', () => {
  const first = key => ranked(metrics,published,'apis',key)[0]
  assert.equal(first('requests').method,'GET')
  assert.equal(first('bytesIn').method,'POST')
  assert.equal(first('bytesOut').method,'GET')
  assert.equal(first('transfer').method,'POST')
  assert.equal(first('transfer').transfer,108)
  assert.equal(first('requests').note,'订单入口')
  assert.equal(metrics.apis[0].method,'POST')
})

test('rank past service observations by service ID, without inferring route latency', () => {
  for (const key of ['errors','p95Ms']) {
    const [old,current] = ranked(metrics,published,'services',key)
    assert.equal(old.id,'old')
    assert.equal(old.note,undefined)
    assert.equal(current.note,'新服务')
  }
  assert.equal(ranked(metrics,published,'routes','requests')[0].p95Ms,null)
  assert.deepEqual(ranked({},published,'apis','transfer'),[])
  assert.equal(label('<other>'),'其他（合并）')
})

test('unreported LLM usage is distinct from measured zero', () => {
  assert.equal(totalTokens({usageSamples:0,inputTokens:100,outputTokens:0}),null)
  assert.equal(totalTokens({usageSamples:1,inputTokens:0,outputTokens:0}),0)
  assert.equal(totalTokens({usageSamples:2,inputTokens:13,outputTokens:8}),21)
})

test('error rate ranking distinguishes idle endpoints from successful traffic', () => {
  const services=[
    {...row,id:'idle',requests:0,errors:0},
    {...row,id:'burst',requests:4,errors:2},
    {...row,id:'healthy',requests:32,errors:0},
    {...row,id:'busy',requests:300,errors:6},
  ]
  assert.deepEqual(ranked({services},published,'services','errorRate').map(s=>[s.id,s.errorRate]),[
    ['burst',.5],['busy',.02],['healthy',0],['idle',null],
  ])
})
