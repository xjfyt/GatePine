import assert from 'node:assert/strict'
import test from 'node:test'
import { advice, decisionFor } from './diagnosis.ts'
import { filterLogs, similarScope, reasonLabel } from './logFilter.ts'

const row = {route:'site',service:'billing',revision:6,method:'GET',status:503,reason:'upstream',requestId:'sample'}
test('identical status codes receive different advice based on recorded evidence', () => {
  assert.match(advice(row), /上游返回/)
  for (const [reason, pattern] of [
    ['no_healthy', /没有可用节点/], ['service_busy', /在途名额/],
    ['plugin_unavailable', /未能完成插件调用/], ['plugin_denied', /授权阶段未放行/],
    ['upstream_error', /通信/], ['upstream_timeout', /响应头/],
    ['stream_error', /流式协议/], ['idle_timeout', /空闲上限/], ['cancelled', /无法确定断开方/],
    ['policy', /策略阶段/], ['forbidden', /来源规则/], ['ai', /AI 路由/],
    ['aggregate', /所有来源/], ['aggregate_partial', /可选来源/], ['aggregate_failed', /未交付/],
    ['aggregate_busy', /聚合名额/], ['aggregate_timeout', /总时限/],
  ]) {
    assert.match(advice({...row,reason}), pattern)
    assert.notEqual(reasonLabel(reason), reason)
  }
  assert.match(advice({...row,status:429,reason:'policy'}), /额度/)
  assert.match(advice({...row,status:401,reason:'policy'}), /身份校验/)
})

test('partial aggregate results stay discoverable as HTTP 200 without invented destinations', () => {
  const partial={...row,reason:'aggregate_partial',status:200,service:'',upstream:''}
  const filters={method:'GET',query:'聚合部分成功',status:'all',minimumMs:0,slowestFirst:false}
  assert.deepEqual(filterLogs([partial,row],new Map(),filters),[partial])
  assert.deepEqual(filterLogs([partial],new Map(),{...filters,status:'error'}),[])
  assert.deepEqual(similarScope(partial),{revision:'6',route:'site',reason:'aggregate_partial'})
})

test('no implied HTTP response or failed node on unclassified and transport events', () => {
  for (const method of ['TLS','TCP','UDP']) {
    assert.match(advice({method,status:503}), /四层/)
  }
  for (const reason of [undefined,'new_kind','toString']) {
    assert.match(advice({...row,reason}), /无法确定/)
  }
  for (const reason of ['udp_queue_full','udp_session_limit','udp_receive_error','udp_reply_budget','udp_reply_timeout']) {
    assert.match(reasonLabel(reason), /^UDP/)
    assert.match(advice({method:'UDP',reason}), /UDP/)
  }
})

test('sample lookup stays constrained to the request, routing revision and route', () => {
  const recorded = {requestId:'sample',revision:6,route:'site',events:[]}
  const items = [{...recorded,route:'new'}, {...recorded,revision:7}, {...recorded,requestId:'other'}, recorded]
  assert.equal(decisionFor(row,items), recorded)
  assert.equal(decisionFor(row), undefined)
  assert.equal(decisionFor(row,items.slice(0,3)), undefined)
  assert.equal(decisionFor({...row,requestId:''},[{...recorded,requestId:''}]), undefined)
  assert.equal(decisionFor({...row,revision:0},[{...recorded,revision:0}]), undefined)
})

test('drilldown composes with previous constraints without inventing missing fields', () => {
  const scope = similarScope(row)
  assert.deepEqual(scope, {revision:'6',service:'billing',route:'site',reason:'upstream'})
  assert.deepEqual(similarScope({revision:0,service:'',route:'',reason:undefined}), {})
  const filters = {method:'GET',query:'',status:'error',minimumMs:0,slowestFirst:false,...scope}
  const rows = [row,{...row,revision:5},{...row,reason:'service_busy'},{...row,status:200},{...row,method:'POST'}]
  assert.deepEqual(filterLogs(rows,new Map(),filters), [row])
})
