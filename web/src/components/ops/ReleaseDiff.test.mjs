import assert from 'node:assert/strict'
import test from 'node:test'
import { aggregateImpact, compareItems, compareConfigs, fieldLabel } from './ReleaseDiff.ts'

test('consumer rotation is visible as a localized field change without any key reference', () => {
  const policy = key => ({id:'rule',consumers:[{id:'tenant',keyEnvs:[key]}]})
  const {items} = compareItems([policy('GATEPINE_KEY_ONE')],[policy('GATEPINE_KEY_TWO')])
  assert.deepEqual(items[0].fields.map(fieldLabel),['业务调用方'])
  assert.doesNotMatch(JSON.stringify(items),/GATEPINE_KEY/)
  assert.equal(fieldLabel('trustedProxies'),'可信代理')
  assert.equal(fieldLabel('responseIdleMs'),'响应体空闲超时')
  assert.equal(fieldLabel('unknownOption'),'unknownOption')
})

test('compares the selected version against the draft, keeping only names and notes', () => {
  const before = [{id:'alpha',weight:1},{id:'beta',note:'旧说明'},{id:'delta'}]
  const selected = [{id:'alpha',weight:2},{id:'beta',note:'新说明'},{id:'gamma'}]
  const result = compareItems(before,selected)
  assert.deepEqual(result.counts,{added:1,removed:1,modified:2,same:0})
  assert.equal(result.total,3)
  assert.deepEqual(result.items.map(({id,change})=>[id,change]),[
    ['alpha','modified'],['beta','modified'],['gamma','added'],['delta','removed'],
  ])
  assert.equal(result.items[1].note,'新说明')
  assert.deepEqual(result.items[0].fields,['weight'])
  assert.deepEqual(result.items[1].fields,['note'])
  assert.equal('weight' in result.items[0],false)
})

test('change labels include added or deleted fields without their payloads', () => {
  const before=[{id:'orders',requestHeaders:{'X-Region':'alpha'},endpoints:['beta']}]
  const selected=[{id:'orders',requestHeaders:{'X-Region':'bravo'},allowIps:['example']}]
  const {items}=compareItems(before,selected)
  assert.deepEqual(items[0].fields,['requestHeaders','endpoints','allowIps'])
  assert.doesNotMatch(JSON.stringify(items),/alpha|beta|bravo|example/)
})

test('object order does not matter, endpoint and resource order do', () => {
  const a={id:'a',headers:{foo:'1',bar:'2'},policyIds:['one','two']}
  const b={id:'b',headers:{},policyIds:[]}
  const selected=[{...b,policyIds:null},{...a,headers:{bar:'2',foo:'1'}}]
  const result=compareItems([a,b],selected)
  assert.equal(result.reordered,true)
  assert.equal(result.counts.same,1)
  assert.equal(result.counts.modified,1)
  const changed=compareItems([a,b],[{id:'new'},{...a,policyIds:['two','one']},b])
  assert.equal(changed.reordered,false)
  assert.equal(changed.counts.modified,1)
})

test('old snapshots omit AI resources and unchanged empty groups', () => {
  const old = {routes:[],services:[],listeners:[],policies:[],certificates:[]}
  assert.deepEqual(compareConfigs(old,old),[])
  const next={...old,aiTargets:[{id:'chat'}]}
  const [row]=compareConfigs(next,old)
  assert.equal(row.key,'aiTargets')
  assert.equal(row.total,0)
  assert.equal(row.counts.removed,1)
  assert.equal(compareConfigs(old,next)[0].counts.added,1)
})

test('preview lists every aggregate affected by a shared source once, including optional reads', () => {
  const service={id:'store',aggregatePaths:['/list','/news'],protocol:'http',endpoints:[{host:'192.0.2.1'}]}
  const route={id:'home',listenerId:'web',policyIds:['auth'],action:'aggregate',aggregate:{sources:[
    {name:'list',serviceId:'store',path:'/list'},
    {name:'news',serviceId:'store',path:'/news',required:false},
  ]}}
  const other={...route,id:'other',aggregate:{sources:[{name:'extra',serviceId:'elsewhere',path:'/different'},route.aggregate.sources[1]]}}
  const empty={routes:[],services:[],listeners:[],policies:[],certificates:[]}
  const base={...empty,services:[service,{id:'elsewhere'}],listeners:[{id:'web'}],policies:[{id:'auth'}],
    routes:[route,other,{id:'proxy',serviceId:'store'}]}
  assert.deepEqual(aggregateImpact(base,structuredClone(base)),[])
  assert.deepEqual(aggregateImpact(empty,base).map(r=>r.action),['新增聚合','新增聚合'])
  assert.deepEqual(aggregateImpact(base,empty).map(r=>r.action),['移除聚合','移除聚合'])
  for (const fields of [
    {aggregatePaths:[...service.aggregatePaths,'/v2']},{allowIps:['10.0.0.0/8']},{denyIps:['192.0.2.2']},
    {endpoints:[{host:'192.0.2.2'}]},{protocol:'https'},{maxInFlight:25},{responseIdleMs:200},
  ]) {
    const next={...base,services:[{...service,...fields},base.services[1]]}
    const rows=aggregateImpact(base,next)
    assert.deepEqual(rows.map(r=>r.id),['home','other'])
    assert.deepEqual(rows[0].refs,['服务 store（'+fieldLabel(Object.keys(fields)[0])+'）'])
    assert.equal(rows[1].action,'关联变更')
  }
  const changed={...base,listeners:[{id:'web',trustedProxies:['192.0.2.3']}],policies:[{id:'auth',apiKeyEnv:'GATEPINE_KEY_NAME'}]}
  const preview=aggregateImpact(base,changed)
  assert.equal(preview[0].refs.length,2)
  assert.doesNotMatch(JSON.stringify(preview),/GATEPINE_KEY_NAME|192\.0\.2\.3/)
  assert.equal(fieldLabel('aggregatePaths'),'聚合许可')
  assert.equal(fieldLabel('aggregate'),'JSON 聚合')
  const notes={...base,routes:[{...route,note:'edited'},other,base.routes[2]],
    services:[{...service,note:'edited'},base.services[1]],policies:[{id:'auth',note:'edited'}]}
  assert.deepEqual(aggregateImpact(base,notes),[])
  const tls={...base,listeners:[{id:'web',certificateIds:['cert']}],certificates:[{id:'cert',certFile:'before.pem'}]}
  const renewed={...tls,certificates:[{id:'cert',certFile:'after.pem'}]}
  assert.deepEqual(aggregateImpact(tls,renewed).map(r=>r.refs),[['监听器 web · 证书 cert'],['监听器 web · 证书 cert']])
})

test('moving a source in the same draft that revokes its old path includes both sides', () => {
  const routes=[{id:'home',action:'aggregate',policyIds:[],aggregate:{sources:[{name:'news',serviceId:'old',path:'/news'}]}}]
  const base={routes,services:[{id:'old',aggregatePaths:['/news']},{id:'new'}],policies:[],listeners:[],certificates:[]}
  const next={...base,routes:[{...routes[0],aggregate:{sources:[{name:'news',serviceId:'new',path:'/v2'}]}}],
    services:[{id:'old'},{id:'new',aggregatePaths:['/v2']}]}
  const [row]=aggregateImpact(base,next)
  assert.equal(row.action,'修改路由')
  assert.deepEqual(row.refs,['服务 old（聚合许可）','服务 new（聚合许可）'])
  assert.equal(row.before.sources[0].serviceId,'old')
  assert.equal(row.after.sources[0].serviceId,'new')
})
