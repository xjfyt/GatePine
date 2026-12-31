import assert from 'node:assert/strict'
import test from 'node:test'
import { affinityLabel } from './affinity.ts'
import {
  affinityIssue, checkListener, checkService, collectSites, consumerPolicies, copySiteDraft,
  planSiteCopy, prepareRoutePolicy, routeBehavior, routeOptions,
} from './resources.ts'

const listener = {id:'web', protocol:'http', bind:'127.0.0.1', port:8000, maxConnections:0}
const services = [{id:'stable',protocol:'http'}, {id:'trial',protocol:'h2c'}]
const policies = [
  {id:'auth',consumers:[{id:'orchid'}]}, {id:'empty',consumers:[]}, {id:'more',consumers:[{id:'tulip'}]},
  {id:'key',apiKeyEnv:'GATEPINE_KEY_DEMO'}, {id:'local',plugin:{id:'test'}},
]
const config = {listeners:[listener],services,policies}
const allowed = consumerPolicies(config)
const base = {id:'orders',action:'proxy',listenerId:'web',host:'shop.example.org',serviceId:'stable',policyIds:[]}
const split = {...base,canaryServiceId:'trial',canaryPercent:10}
const byIp = {source:'clientIp'}
const sticky = {...byIp,sticky:true}
const account = {source:'consumer',sticky:true}

test('legacy routes preserve their wire shape and default summary',()=>{
  assert.deepEqual(routeOptions(base,true,false,services),{})
  assert.deepEqual(routeOptions(split,true,true,services),{canaryServiceId:'trial',canaryPercent:10})
  assert.equal(routeBehavior(base),'代理')
  assert.equal(affinityLabel(undefined,true),'')
})

test('source grouping and node affinity are independent, using the active rollout switch',()=>{
  for (const affinity of [byIp,{...byIp,sticky:false},sticky]) {
    for (const canaryPercent of [1,99,100]) {
      const saved = routeOptions({...split,affinity,canaryPercent},true,true,services)
      assert.deepEqual(saved,{canaryServiceId:'trial',canaryPercent,affinity})
      assert.notEqual(saved.affinity,affinity)
    }
  }
  assert.throws(()=>routeOptions({...split,affinity:byIp},true,false,services),/节点保持/)
  assert.deepEqual(routeOptions({...split,affinity:sticky},true,false,services),{affinity:sticky})
  assert.match(routeBehavior({...split,affinity:byIp}),/IP 分流/)
  assert.match(affinityLabel(byIp,true),/来源 IP 分流 · 节点轮询/)
  assert.match(affinityLabel(sticky,true),/分流 · 保持节点/)
  assert.match(affinityLabel(sticky,false),/来源 IP 保持节点/)
})

test('consumer identity needs one internal policy, sticky nodes and no partial rollout',()=>{
  assert.deepEqual([...allowed],['auth','more'])
  const route = {...split,affinity:account,policyIds:['auth','local']}
  assert.deepEqual(routeOptions(route,true,false,services,allowed),{affinity:account})
  assert.doesNotThrow(()=>prepareRoutePolicy(config,route))
  assert.deepEqual(routeOptions({...route,canaryPercent:100},true,true,services,allowed),
    {affinity:account,canaryServiceId:'trial',canaryPercent:100})
  for (const value of [1,50,99])
    assert.throws(()=>routeOptions({...route,canaryPercent:value},true,true,services,allowed),/部分灰度/)
  for (const policyIds of [[],['key'],['local'],['empty'],['auth','more'],['missing']])
    assert.throws(()=>routeOptions({...route,policyIds},true,false,services,allowed),/一项业务调用方/)
  assert.match(affinityIssue(route,true,false,new Set()),/创建/)
  assert.throws(()=>prepareRoutePolicy(config,{...route,policyIds:['auth','key']}),/不可与单密钥/)
  for (const affinity of [{source:'consumer'},{...account,sticky:false}])
    assert.throws(()=>routeOptions({...route,affinity},true,false,services,allowed),/节点保持/)
  assert.equal(affinityLabel(account,true),'按调用方保持节点')
})

test('a changed protocol, action or unknown option cannot silently remove affinity',()=>{
  const grouped = {...base,affinity:sticky}
  const current = {...config,routes:[grouped]}
  assert.match(checkListener({...listener,protocol:'tcp'},current,'web'),/分组设置/)
  assert.match(checkService({id:'stable',protocol:'udp'},current,'stable'),/节点保持/)
  assert.throws(()=>routeOptions(grouped,false,false,services),/反向代理/)
  for (const action of ['ai','static','redirect'])
    assert.throws(()=>routeOptions({...grouped,action},true,false,services),/反向代理/)
  for (const affinity of [{source:'cookie'},{...byIp,sticky:1},{...byIp,header:'x-test'}])
    assert.throws(()=>routeOptions({...split,affinity},true,true,services),/未知/)
})

test('copying a site keeps independent grouping settings and checks the current policy list',()=>{
  const route = {...base,affinity:account,policyIds:['auth']}
  const current = {...config,routes:[route,{...split,id:'items',affinity:byIp}]}
  const [site] = collectSites(current)
  const host = 'trial.example.org'
  const copy = copySiteDraft(current,site,host,true)
  assert.notEqual(copy.routes[2].id,route.id)
  assert.deepEqual(copy.routes.slice(2).map(r=>r.affinity),[account,byIp])
  copy.routes[2].affinity.source = 'clientIp'
  assert.deepEqual(route.affinity,{source:'consumer',sticky:true})
  assert.throws(()=>planSiteCopy({...current,policies:[]},site,host),/orders · .*创建/)
})
