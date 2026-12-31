import assert from 'node:assert/strict'
import test from 'node:test'
import * as rules from './PolicyRules.ts'
import { bindingPlan, reviewBindings, routeOptions, togglePage } from './BindingPlan.ts'

const policy = (id,fields={})=>({id,apiKeyEnv:'',corsOrigin:'',...fields})
const rule = (id,policyIds=[],fields={})=>({
  id,listenerId:'web',host:'shop.test',pathPrefix:'/orders',policyIds,action:'proxy',serviceId:'store',...fields,
})
function sample(){
  return {
    listeners:[{id:'web',protocol:'http'},{id:'secure',protocol:'https'},{id:'db',protocol:'tcp'}],
    policies:[policy('base'),policy('cors',{corsOrigin:'https://app.test'}),policy('quota'),policy('audit')],
    routes:[rule('orders',['base','cors'],{note:'订单',canaryServiceId:'gray'}),
      rule('private',['audit'],{listenerId:'secure'}),rule('other',['audit','base']),rule('tcp',[],{listenerId:'db'})],
    services:[{id:'store',note:'商品服务'},{id:'gray',note:'灰度'},{id:'provider',note:'生成摘要'}],
  }
}
const plan = (cfg,ids,targets=['orders'],mode='append')=>bindingPlan(cfg,ids,new Set(targets),mode,rules)
const owner = ()=>({
  username:'editor',role:'operator',draftOwnerId:'local',revision:12,config:sample(),
  api:async()=>({changes:['routes'],warnings:[]}),
})
const review = ctx=>reviewBindings(ctx,['quota'],new Set(['orders']),'append',rules)
const mounted = ()=>true

test('redirect policy checks cover single and bulk edits without exposing header values',()=>{
  const cfg = sample()
  const route = cfg.routes[0] = rule('orders',[],{action:'redirect',redirect:'/api/',redirectKeepQuery:true})
  const conflicting = policy('location',{responseHeaders:{LoCaTiOn:'https://private.test'}})
  cfg.policies.push(conflicting)
  const blocked = plan(cfg,['location'],['orders','private'])
  assert.equal(blocked.blocked,1)
  assert.match(blocked.rows[0].conflict,/Location/)
  assert.doesNotMatch(blocked.rows[0].conflict,/private\.test/)
  assert.deepEqual(route.policyIds,[])
  assert.match(rules.routePolicyIssue(route,{removeResponseHeaders:['LOCATION']}),/Location/)
  assert.equal(rules.routePolicyIssue(route,{requestHeaders:{Location:'x'}}),'')
  assert.equal(rules.routePolicyIssue(route,{responseHeaders:{'Content-Location':'x'}}),'')
  route.policyIds = ['location']
  assert.equal(plan(cfg,['location'],['orders'],'remove').blocked,0)
  route.policyIds = []
  route.redirectKeepQuery = false
  assert.equal(plan(cfg,['location']).blocked,0)
})

test('consumer affinity keeps its caller identity in both single and batch policy edits',()=>{
  const cfg=sample()
  const route=cfg.routes[0]
  route.affinity={source:'consumer',sticky:true}
  const original=cfg.policies[0]
  original.consumers=[{id:'team',keyEnvs:['GATEPINE_KEY_FIRST']}]
  const map=new Map(cfg.policies.map(p=>[p.id,p]))
  const change=(next,bound)=>rules.removesAffinityIdentity(route,map,next,bound)
  assert.equal(change(original,false),true)
  assert.equal(change({...original,consumers:[],apiKeyEnv:'GATEPINE_KEY_SHARED'},true),true)
  assert.equal(change({...original,consumers:[{id:'team',keyEnvs:['GATEPINE_KEY_SECOND']}]},true),false)
  assert.equal(change(cfg.policies[1],false),false)
  const report=plan(cfg,['base'],['orders','other'],'remove')
  assert.equal(report.blocked,1)
  assert.match(report.rows[0].conflict,/调用方/)
  assert.deepEqual(route.policyIds,['base','cors'])
  assert.equal(plan(cfg,['quota']).blocked,0)
  route.affinity={source:'clientIp',sticky:true}
  assert.equal(change(original,false),false)
  assert.equal(plan(cfg,['base'],['orders'],'remove').blocked,0)
})

test('ordered addition retains existing slots and distinguishes partial skips from no-op routes',()=>{
  const cfg = sample(), copy = structuredClone(cfg)
  const plan1 = plan(cfg,['audit','base','quota'],['orders','private'])
  assert.deepEqual(cfg,copy)
  assert.deepEqual(plan1.rows[0].before,['base','cors'])
  assert.deepEqual(plan1.rows[0].after,['base','cors','audit','quota'])
  assert.deepEqual(plan1.rows[0].skip,['base'])
  assert.deepEqual(plan1.rows[1].skip,['audit'])
  assert.equal(plan1.skipped,2)
  assert.equal(plan1.edits,4)
  assert.equal(plan1.changed,2)
  assert.equal(plan1.blocked,0)
  assert.deepEqual(plan1.counts,[
    {id:'audit',before:2,after:3,outside:1},
    {id:'base',before:2,after:3,outside:1},
    {id:'quota',before:0,after:2,outside:0},
  ])
  const none=plan(cfg,['cors','base'])
  assert.equal(none.changed,0)
  assert.equal(none.skipped,2)
  assert.equal(none.routes[0],cfg.routes[0])
})

test('removal changes only selected route references and leaves original resources intact',()=>{
  const cfg=sample()
  const next=plan(cfg,['base','audit'],['orders'],'remove')
  assert.deepEqual(next.routes[0].policyIds,['cors'])
  assert.deepEqual(next.rows[0].skip,['audit'])
  assert.equal(next.routes[2],cfg.routes[2])
  assert.equal(next.routes[3],cfg.routes[3])
  assert.equal(cfg.policies.length,4)
  assert.deepEqual(next.counts[0],{id:'base',before:2,after:1,outside:1})
})

test('selection spans pages and relates sites, route notes, primary, canary and AI services',()=>{
  const cfg=sample()
  cfg.aiTargets=[{routeId:'private',id:'west',alias:'chat',serviceId:'provider',keyEnv:'PRIVATE'}]
  const choices=routeOptions(cfg)
  assert.deepEqual(choices.map(o=>o.route.id),['orders','private','other'])
  for (const term of ['web','shop.test','/orders','shop.test/orders','订单','gray','商品服务','灰度'])
    assert.ok(choices[0].terms.some(value=>value.includes(term)))
  for (const term of ['west','chat','provider','生成摘要']) assert.ok(choices[1].terms.includes(term))
  assert.ok(!choices[1].terms.includes('PRIVATE'))
  const old=new Set(['private'])
  const next=togglePage(old,choices.slice(2),true)
  assert.deepEqual([...old],['private'])
  assert.deepEqual([...next],['private','other'])
  assert.deepEqual([...togglePage(next,choices.slice(2),false)],['private'])
})

test('absent, duplicate and non-web targets cannot silently alter the rest of a selection',()=>{
  const cfg=sample()
  for(const ids of [[],['absent'],['base','base']]) assert.throws(()=>plan(cfg,ids))
  for(const targets of [[],['orders','absent'],['orders','tcp']]) assert.throws(()=>plan(cfg,['base'],targets))
  cfg.routes.push(rule('orders'))
  assert.throws(()=>plan(cfg,['quota']),/重复/)
})

test('the 16 policy limit applies to unique final bindings and to batch input',()=>{
  const cfg=sample()
  const ids=Array.from({length:17},(_,i)=>'p'+i)
  cfg.policies.push(...ids.map(id=>policy(id)))
  assert.equal(plan(cfg,['base','cors',...ids.slice(0,14)]).blocked,0)
  const extra = plan(cfg,ids.slice(0,15),['orders','other','private'])
  assert.equal(extra.blocked,2)
  assert.equal(extra.changed,1)
  assert.match(extra.rows[0].conflict,/16/)
  assert.throws(()=>plan(cfg,ids),/16/)
})

test('a conflict within the selected policies blocks the entire candidate',async()=>{
  const ctx=owner()
  let called=false
  ctx.api=()=>{called=true}
  ctx.config.policies.push(policy('public',{corsOrigin:'*'}))
  const report=reviewBindings(ctx,['public'],new Set(['private','orders']),'append',rules)
  assert.equal(report.blocked,1)
  assert.equal(report.changed,1)
  assert.match(report.rows[0].conflict,/跨域/)
  await assert.rejects(report.save(mounted),/冲突/)
  assert.equal(called,false)
  assert.deepEqual(ctx.config.routes[1].policyIds,['audit'])
  assert.equal(plan(ctx.config,['public','cors'],['private']).blocked,1)
  ctx.config.policies.push(policy('similar',{corsOrigins:['https://app.test']}))
  assert.equal(plan(ctx.config,['similar']).blocked,0)
})

test('API key aliases can agree while distinct keys or multiple consumer groups conflict',()=>{
  const cfg=sample()
  const key=apiKeyEnv=>({apiKeyEnv})
  cfg.policies.push(policy('k',key('ONE')),policy('k2',key('TWO')),policy('k3',key('ONE')),
    policy('team',{consumers:[{}]}),policy('team2',{consumers:[{}]}))
  assert.equal(plan(cfg,['k','k3']).blocked,0)
  for(const ids of [['k','k2'],['team','k3'],['k3','team'],['team','team2']])
    assert.match(plan(cfg,ids).rows[0].conflict,/鉴权/)
})

test('AI needs a credential independently of local plugin limits',()=>{
  const cfg=sample()
  cfg.routes[0].action='ai'
  cfg.policies[0].apiKeyEnv='ONE'
  cfg.policies.push(policy('external',{plugin:{credential:'bearer'}}),policy('a',{plugin:{}}),policy('b',{plugin:{}}))
  assert.match(plan(cfg,['base'],['orders'],'remove').rows[0].conflict,/保留/)
  assert.match(plan(cfg,['external']).rows[0].conflict,/Bearer/)
  assert.match(plan(cfg,['a','b']).rows[0].conflict,/插件/)
  assert.equal(plan(cfg,['a']).blocked,0)
})

test('batch edits search every source and check required authentication, headers and plugin timeouts',()=>{
  const cfg=sample()
  const sources=[{name:'sales',serviceId:'store',path:'/sale'},{name:'extra',serviceId:'gray',path:'/v2',required:false}]
  cfg.routes[0]=rule('orders',['base'],{serviceId:'',action:'aggregate',aggregate:{sources,timeoutMs:500}})
  cfg.policies[0].apiKeyEnv='GATEPINE_KEY_SHOP'
  cfg.policies.push(policy('set',{requestHeaders:{'x-a':'one'}}),policy('check',{plugin:{timeoutMs:0}}))
  const terms=routeOptions(cfg)[0].terms
  for (const term of ['JSON 聚合','extra','/sale','/v2','gray','灰度','商品服务']) assert.ok(terms.includes(term))
  assert.match(plan(cfg,['base'],['orders'],'remove').rows[0].conflict,/保留/)
  assert.match(plan(cfg,['set']).rows[0].conflict,/请求头/)
  assert.match(plan(cfg,['check']).rows[0].conflict,/插件超时/)
  assert.equal(plan(cfg,['quota']).blocked,0)
  assert.equal(plan(cfg,['set','check'],['private']).blocked,0)
})

test('server validation uses the full draft and returns warnings without replacing unrelated fields',async()=>{
  const ctx=owner()
  const original=ctx.config.routes[1]
  const draft=ctx.config
  ctx.api=async(path,method,body)=>{
    assert.equal(path,'/preview')
    assert.equal(method,'POST')
    assert.equal(body.baseRevision,12)
    assert.equal(body.config.policies,draft.policies)
    assert.deepEqual(draft.routes[0].policyIds,['base','cors'])
    assert.deepEqual(body.config.routes[0].policyIds,['base','cors','quota'])
    return {changes:['policies'],warnings:['check changes'],config:sample()}
  }
  assert.equal(await review(ctx).save(mounted),1)
  assert.equal(ctx.config,draft)
  assert.equal(ctx.config.routes[1],original)
  assert.deepEqual(ctx.config.routes[0].policyIds,['base','cors','quota'])
  assert.equal(ctx.revision,12)
})

test('permission, target identity, revision, unmount and concurrent edits invalidate pending validation',async()=>{
  assert.throws(()=>review({...owner(),role:'viewer'}),/权限/)
  for(const change of [ctx=>ctx.revision++, ctx=>ctx.role='viewer',ctx=>ctx.username='other',
    ctx=>ctx.draftOwnerId='changed',ctx=>ctx.config=structuredClone(ctx.config),
    ctx=>ctx.config.routes[1].note='keep',ctx=>ctx.config.policies[0].note='edit',ctx=>ctx.closed=true]){
    const ctx=owner()
    const old=ctx.config.routes
    ctx.api=async()=>{change(ctx);return {warnings:[],changes:[]}}
    await assert.rejects(review(ctx).save(()=>!ctx.closed),/重新预览/)
    assert.deepEqual(old[0].policyIds,['base','cors'])
  }
  const ctx=owner()
  const stale=review(ctx)
  ctx.revision++
  ctx.api=()=>assert.fail('stale previews must not be submitted')
  await assert.rejects(stale.save(mounted),/重新预览/)
})

test('server error and incomplete acknowledgement preserve the original draft',async()=>{
  for (const api of [async()=>{throw Error('409')},async()=>({changes:[]})]) {
    const ctx={...owner(),api}
    const before=structuredClone(ctx.config)
    await assert.rejects(review(ctx).save(mounted))
    assert.deepEqual(ctx.config,before)
  }
})
