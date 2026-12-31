import assert from 'node:assert/strict'
import test from 'node:test'
import { compare, equal, index } from './merge.ts'

const origin = {id:'api',note:'original',endpoints:[{host:'localhost',port:8080}],timeoutMs:1500}
const route = {id:'home',listenerId:'web',serviceId:'api',policyIds:['log'],headers:{ x:'1',y:'2' }}
const initial = {
  services:[origin],routes:[route],listeners:[{id:'web'}],certificates:[],policies:[{id:'log',note:'before'}],
}
const pick = (...pairs)=>new Map(pairs.map(([row,side])=>[row.key,side]))
const change = (service={},rule={})=>({...initial,services:[{...origin,...service}],routes:[{...route,...rule}]})
const list = ids=>({...initial,policies:ids.split('').map(id=>({id})),routes:[]})

test('different fields on one resource merge without changing any input and header key order does not matter',()=>{
  const draft = change({note:'local'},{headers:{y:'2',x:'1'}})
  const live = change({timeoutMs:3500},{note:'editor'})
  const prior = JSON.stringify([initial,draft,live])
  const plan = compare(initial,draft,live)(pick())
  assert.equal(plan.conflicts.length,0)
  assert.equal(plan.changes.length,3)
  assert.deepEqual(plan.config,change({note:'local',timeoutMs:3500},{note:'editor'}))
  assert.deepEqual(plan.review,['路由 · home → 服务 · api'])
  assert.equal(JSON.stringify([initial,draft,live]),prior)
  assert.equal(equal({a:1,b:[1,2]},{b:[1,2],a:1}),true)
  assert.equal(equal({a:1,b:[1,2]},{b:[2,1],a:1}),false)
})

test('conflicting scalar, order-sensitive array and map require independent choices; removed fields stay absent',()=>{
  const draft = change({note:'edited',endpoints:[{port:8081}]},{headers:{x:'1'},requestId:true})
  const live = change({note:'published',endpoints:[{port:8082}]},{headers:{y:'2'}})
  delete draft.services[0].timeoutMs
  const resolve = compare(initial,draft,live)
  const first = resolve(pick())
  assert.equal(first.unresolved,3)
  assert.equal(first.config,undefined)
  assert.deepEqual(first.conflicts.map(c=>c.field),['note','endpoints','headers'])
  const [note,endpoints,headers] = first.conflicts
  assert.equal(resolve(pick([note,'draft'])).config,undefined)
  assert.equal(resolve(pick([note,'draft'],[endpoints,'live'],[headers,'unknown'])).config,undefined)
  const final = resolve(pick([note,'draft'],[endpoints,'live'],[headers,'live']))
  assert.deepEqual(final.config.services,[{id:'api',note:'edited',endpoints:[{port:8082}]}])
  assert.deepEqual(final.config.routes,[{...route,headers:{y:'2'},requestId:true}])
})

test('deletion versus edit cannot strand a route and changing the choice repairs the plan',()=>{
  const resolve = compare(initial,{...initial,services:[]},change({timeoutMs:1000}))
  const conflict = resolve(pick()).conflicts[0]
  assert.equal(conflict.field,undefined)
  const invalid = resolve(pick([conflict,'draft']))
  assert.match(invalid.problem,/home.*api/)
  assert.equal(invalid.config,undefined)
  assert.equal(invalid.conflicts.length,1)
  const valid = resolve(pick([conflict,'live']))
  assert.equal(valid.config.services[0].timeoutMs,1000)
  assert.equal(valid.problem,'')
  assert.deepEqual(compare(initial,{...initial,routes:[],services:[]},initial)(pick()).config.services,[])
})

test('new resources with the same ID require a whole-row decision, matching adds and removals agree',()=>{
  const a = {...initial,policies:[...initial.policies,{id:'shared',note:'mine'}]}
  const b = {...initial,policies:[...initial.policies,{id:'shared',note:'other'}]}
  const resolve = compare(initial,a,b)
  const conflict = resolve(pick()).conflicts[0]
  assert.equal(conflict.field,undefined)
  assert.deepEqual(resolve(pick([conflict,'draft'])).config.policies,a.policies)
  assert.deepEqual(compare(initial,a,a)(pick()).config,a)
  assert.deepEqual(compare(a,initial,initial)(pick()).config,initial)
})

test('single-sided ordering wins, disjoint inserts keep their anchors and competing inserts need a decision',()=>{
  const ids = p=>p.config.policies.map(x=>x.id).join('')
  const base = list('abc')
  const reordered = compare(base,list('bac'),base)(pick())
  assert.equal(ids(reordered),'bac')
  assert.equal(reordered.changes[0].field,'顺序')
  assert.equal(ids(compare(base,list('axbc'),list('abyc'))(pick())),'axbyc')
  const resolve = compare(base,list('axbc'),list('aybc'))
  const order = resolve(pick()).conflicts[0]
  assert.equal(order.field,'顺序')
  assert.equal(ids(resolve(pick([order,'draft']))),'axybc')
  assert.equal(ids(resolve(pick([order,'live']))),'ayxbc')
})

test('a choice between two orderings expires when another choice changes the surviving IDs',()=>{
  const base = list('abcd')
  const mine = list('bac')
  const live = list('cbad')
  live.policies[3].note='edit'
  const resolve = compare(base,mine,live)
  const [removed,order] = resolve(pick()).conflicts
  const next = resolve(pick([removed,'draft'],[order,'draft']))
  assert.equal(next.unresolved,1)
  const final = resolve(pick([removed,'draft'],[next.conflicts[1],'live']))
  assert.deepEqual(final.config.policies.map(x=>x.id),['c','b','a'])
})

test('dangling canary, policy, listener, certificate, AI route and service references fail closed',()=>{
  for (const config of [
    change({},{canaryServiceId:'gone'}),change({},{policyIds:['gone']}),change({},{listenerId:'gone'}),
    {...initial,listeners:[{id:'web',certificateIds:['gone']}]},
    {...initial,aiTargets:[{id:'one',routeId:'gone',serviceId:'api'}]},
    {...initial,aiTargets:[{id:'one',routeId:'home',serviceId:'gone'}]},
  ]) {
    const result = compare(initial,config,initial)(pick())
    assert.equal(result.config,undefined)
    assert.match(result.problem,/gone/)
  }
  const extra = {...initial,routes:[route,{...route,id:'second'}]}
  const changed = {...extra,policies:[{id:'log',note:'changed'}]}
  assert.deepEqual(compare(extra,changed,extra)(pick()).review,
    ['路由 · home → 策略 · log','路由 · second → 策略 · log'])
})

test('combining a new aggregate reader with removal of its service or path fails closed',()=>{
  const service={...origin,aggregatePaths:['/items','/news']}
  const base={...initial,services:[service],routes:[]}
  const sources=[{name:'items',serviceId:'api',path:'/items'},{name:'news',serviceId:'api',path:'/news',required:false}]
  const draft={...base,routes:[{...route,serviceId:'',action:'aggregate',aggregate:{sources}}]}
  for (const services of [[],[{...service,aggregatePaths:['/items']}],[origin]]) {
    const result=compare(base,draft,{...base,services})(pick())
    assert.equal(result.config,undefined)
    assert.match(result.problem,/home.*api/)
  }
  const live={...base,services:[{...service,maxInFlight:20}]}
  const plan=compare(base,draft,live)(pick())
  assert.deepEqual(plan.review,['路由 · home → 服务 · api'])
  assert.deepEqual(plan.config.routes,draft.routes)
  for (const aggregate of [null,{}, {sources:[{}]}, {sources:[null]}]) {
    const malformed={...draft,routes:[{...draft.routes[0],aggregate}]}
    assert.match(compare(base,malformed,live)(pick()).problem,/聚合/)
  }
})

test('reject duplicate, unknown, malformed and deeply nested input; retain literal object keys safely',()=>{
  for (const invalid of [
    {...initial,policies:[{id:'a'},{id:'a'}]}, {...initial,listeners:undefined}, {...initial,unknown:[]},
    {...initial,services:[{id:'..'}]}, {...initial,policies:[null]}, change({timeoutMs:2**55}),
    change({note:Array.from({length:20}).reduce(value=>[value],'')}),
  ]) assert.throws(()=>index(invalid))
  const special = JSON.parse('{"__proto__":"value","constructor":"literal"}')
  const result = compare(initial,change({},{headers:special}),initial)(pick())
  assert.deepEqual(result.config.routes[0].headers,special)
  assert.equal(Object.hasOwn(result.config.routes[0].headers,'__proto__'),true)
})

test('order is symmetric without a conflict and neither side silently loses an added resource',()=>{
  const permutations = ids=>['', ...[...ids].flatMap(id=>permutations(ids.replace(id,'')).map(rest=>id+rest))]
  const variants = permutations('abc').map(list)
  const base = list('ab')
  for (const a of variants) for (const b of variants) {
    const left = compare(base,a,b)(pick())
    const right = compare(base,b,a)(pick())
    assert.equal(left.unresolved,right.unresolved)
    assert.deepEqual(left.config,right.config)
    if (left.config) {
      const old = id=>a.policies.some(item=>item.id===id) && b.policies.some(item=>item.id===id)
      const ids = ['a','b'].filter(old)
      if (a.policies.concat(b.policies).some(item=>item.id==='c')) ids.push('c')
      assert.deepEqual(left.config.policies.map(item=>item.id).sort(),ids)
    }
  }
})
