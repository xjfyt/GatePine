// Run with Node 24 using node --test src/components/net/resources.test.mjs
import assert from 'node:assert/strict'
import test from 'node:test'
import { resourceLinks, aiApiPath, describeTarget, prepareRoutePolicy, address, collectSites, copySiteDraft, checkListener, checkService, validAddress, validSite, checkNote, parseIpList, routeBehavior, routeOptions } from './resources.ts'

const listener = { id: 'web', protocol:'http', bind:'0.0.0.0', port:8000, maxConnections:0, certificateIds:[] }
const config = { listeners:[listener], services:[], routes:[], certificates:[], policies:[] }
const live = {id:'stable', protocol:'http'}
const next = {id:'next', protocol:'h2c'}
const split = {id:'orders',action:'proxy',listenerId:'web',exactPath:true,serviceId:'stable',canaryServiceId:'next',canaryPercent:10}

test('exact match and rollout controls disappear from incompatible saved actions', () => {
  const services = [live,next]
  assert.deepEqual(routeOptions(split,true,true,services),{exactPath:true,canaryServiceId:'next',canaryPercent:10})
  assert.deepEqual(routeOptions(split,true,false,services),{exactPath:true})
  assert.deepEqual(routeOptions({...split,exactPath:false},true,false,services),{})
  assert.deepEqual(routeOptions(split,false,true,services),{})
  assert.deepEqual(routeOptions({...split,action:'ai'},true,true,services),{})
  for (const action of ['static','redirect'])
    assert.deepEqual(routeOptions({...split,action},true,true,services),{exactPath:true})
})

test('rollout validates percent bounds, pairing and web upstream protocols', () => {
  for (const canaryPercent of [undefined,0,101,1.5,-1,''])
    assert.throws(()=>routeOptions({...split,canaryPercent},true,true,[live,next]),/灰度比例/)
  for (const canaryPercent of [1,100])
    assert.equal(routeOptions({...split,canaryPercent},true,true,[live,{...next,protocol:'https'}]).canaryPercent,canaryPercent)
  for (const canaryServiceId of ['','stable','missing'])
    assert.throws(()=>routeOptions({...split,canaryServiceId},true,true,[live,next]),/灰度服务/)
  for (const protocol of ['udp','tcp','tls'])
    assert.throws(()=>routeOptions(split,true,true,[live,{...next,protocol}]),/HTTP/)
})

test('a canary is protected like a primary upstream, even at 100 percent', () => {
  const rule = {...split,canaryPercent:100}
  const cfg = {...config,services:[live,next],routes:[rule]}
  assert.equal(describeTarget(rule),'stable / next')
  const links = resourceLinks(cfg)
  for (const s of cfg.services) {
    assert.deepEqual([...links.perService.get(s.id)], [rule])
    assert.match(checkService({...s,protocol:'tcp'},cfg,s.id),/灰度分流/)
  }
  assert.match(checkListener({...listener,protocol:'udp'},cfg,listener.id), /灰度分流/)
  assert.deepEqual(links.perListener.get(listener.id), [rule])
  assert.equal(resourceLinks({...cfg,routes:[{...rule,canaryServiceId:''}]}).perService.has(next.id),false)
})

test('accepts IPv4/IPv6 literals only for binds', () => {
  for (const host of ['0.0.0.0', '127.0.0.1', '::', '2001:db8::1']) assert.ok(validAddress(host))
  for (const host of ['256.1.1.1','127.1','example.com','[::1]','123::foo','001.1.1.1']) assert.ok(!validAddress(host))
  assert.equal(address('::1', 9000), '[::1]:9000')
})

test('accepts same UDP port, catches TCP transport conflicts and missing certificates', () => {
  const edited = { ...listener, id:'other', bind:'127.0.0.1' }
  assert.equal(checkListener(listener, config, 'web'), '')
  assert.equal(checkListener({...edited,protocol:'udp'}, config), '')
  assert.match(checkListener({...edited,protocol:'tcp'}, config), /冲突/)
  assert.match(checkListener({...edited,protocol:'https',port:443}, config), /证书/)
  assert.match(checkListener({...edited,port:0}, config), /端口/)
})

test('trusted proxies are opt-in, family-aware, HTTP-only and capped at 64 rules', () => {
  const check = (trustedProxies, protocol='http') => checkListener({...listener,trustedProxies,protocol},config,'web')
  assert.equal(check(['192.0.2.1','10.0.1.0/24','::1','::ffff:192.0.2.1/120','2001:db8::/32']),'')
  assert.equal(check(Array.from({length:64},(_,i)=>'192.0.2.'+i)),'')
  assert.match(check(Array(65).fill('127.0.0.1')),/64/)
  for (const invalid of ['192.0.2.100:80','::1/129','example.org','2001:db8:','::ffff:10.0.0.1/80']) {
    assert.match(check(['::1',invalid]),/可信代理第 2 项/)
  }
  for (const protocol of ['udp','tcp','tls']) {
    assert.equal(check([],protocol),'')
    assert.match(check(['127.0.0.1'],protocol),/HTTP/)
  }
})

test('trusted ranges reject complete address spaces even when split, nested or IPv4-mapped', () => {
  const check = trustedProxies => checkListener({...listener,trustedProxies},config,'web')
  for (const entries of [
    ['0.0.0.0/0'],['::/0'],['::ffff:10.0.0.1/96'],
    ['0.0.0.0/1','::ffff:128.0.0.0/97'],
    ['192.0.2.0/2','128.0.0.0/2','1.2.3.4/1','127.0.0.1'],
    ['8000::/1','2001:db8::/2','4000::/2'],
    ['0:0:0:0:0:0:0:0/1','ffff:0:0:0:0:0:1:2/1']
  ]) assert.match(check(entries),/不能覆盖全部/)
  assert.equal(check(['0.0.0.0/1','192.0.2.0/2','8000::/1']),'')
  assert.equal(check(['::ffff:0:0:0/64','::ffff:10.0.0.1/128']),'')
})

test('request ID is available for HTTP actions only and survives a switch to AI', () => {
  for (const action of ['proxy','static','redirect','ai']) {
    const route = {...split,action,requestId:true}
    assert.equal(routeOptions(route,true,false,[]).requestId,true)
    assert.deepEqual(routeOptions(route,false,false,[]),{})
    assert.equal(routeOptions({...route,requestId:false},true,false,[]).requestId,undefined)
  }
  const cfg = {...config,routes:[{listenerId:'web',requestId:true}]}
  assert.match(checkListener({...listener,protocol:'tls'},cfg,'web'),/请求 ID/)
})

test('groups sites by case-insensitive hostname and listener, skipping TCP', () => {
  const listeners = [listener, {...listener,id:'intranet'}, {...listener,id:'db',protocol:'tcp'}]
  const routes = [
    {id:'a', listenerId:'web',host:'SITE.example.com'},
    {id:'b', listenerId:'db'},
    {id:'c', listenerId:'intranet',host:'site.example.com'},
    {id:'d', listenerId:'web',host:'site.example.com'}
  ]
  assert.deepEqual(collectSites({...config,listeners,routes}).map(s=>s.routes.map(r=>r.id)), [['a','d'],['c']])
})

test('rejects unsupported hosts, duplicate nodes and invalid ports', () => {
  const node = { host:'orders.internal', port:443, weight:1, backup:false }
  const service = {id:'orders', protocol:'https', endpoints:[node], serverName:'', healthPath:'', retries:0, timeoutMs:0}
  assert.equal(checkService(service,config),'')
  assert.match(checkService({...service,endpoints:[node,node]},config), /重复/)
  assert.match(checkService({...service,endpoints:[{...node,host:'https://orders'}]},config), /主机/)
  assert.match(checkService({...service,endpoints:[{...node,port:99999}]},config), /端口/)
})

test('checks protocol-specific probes and rollout limits', () => {
  const service = {id:'db',protocol:'tcp',healthPath:'tcp',serverName:'',timeoutMs:0,retries:0,
    endpoints:[{host:'db',port:3306,weight:1,backup:false}]}
  assert.equal(checkService(service,config),'')
  assert.match(checkService({...service,healthPath:'/health'},config), /TCP/)
  assert.match(checkService({...service,protocol:'udp'},config), /UDP/)
  assert.match(checkService({...service,retries:6},config), /重试/)
  assert.match(checkService({...service,timeoutMs:3600001},config), /超时/)
  assert.match(checkListener({...listener,id:'..'},config), /标识/)
  assert.match(checkListener({...listener,protocol:'https',certificateIds:['missing']},config,'web'), /证书/)
})

test('service protection accepts integer bounds and is disabled on non-HTTP upstreams', () => {
  const service = {id:'svc',protocol:'http',timeoutMs:0,retries:0,endpoints:[{host:'db',port:8080,weight:1}]}
  for (const protocol of ['http','https','h2c']) {
    for (const [maxInFlight,responseIdleMs] of [[0,0],[1,1],[1_000_000,86_400_000]])
      assert.equal(checkService({...service,protocol,maxInFlight,responseIdleMs},config),'')
  }
  for (const invalid of [1.1,-1,'',1_000_001])
    assert.match(checkService({...service,maxInFlight:invalid},config),/服务并发/)
  for (const invalid of [1.1,-1,'',86_400_001])
    assert.match(checkService({...service,responseIdleMs:invalid},config),/响应体空闲/)
  for (const protocol of ['udp','tcp']) {
    assert.equal(checkService({...service,protocol,maxInFlight:0,responseIdleMs:0},config),'')
    assert.match(checkService({...service,protocol,maxInFlight:1},config),/HTTP/)
    assert.match(checkService({...service,protocol,responseIdleMs:1},config),/HTTP/)
  }
})

test('accepts DNS and IP sites but rejects wildcard IP blocks', () => {
  for (const host of ['*','localhost','*.example.org','127.0.0.1','::1','[::1]']) assert.ok(validSite(host))
  for (const host of ['','*.127.0.0.1','127.0.0.1:443','site_name','*.']) assert.ok(!validSite(host))
})

test('notes allow 512 Unicode characters and reject controls and line separators', () => {
  assert.equal(checkNote('运营中心 🧭 · 上海 2 号机房'), '')
  assert.equal(checkNote('🌲'.repeat(512)), '')
  assert.match(checkNote('海'.repeat(513)), /512/)
  for (const control of ['\n','\r','\t','\x7f','\u2028']) assert.match(checkNote('前'+control+'后'), /单行/)
})

test('IP lists accept IPv4, IPv6, CIDR and local punctuation, and reject invalid entries', () => {
  const service = {id:'internal',protocol:'tcp',endpoints:[{host:'db',port:5432,weight:1}],timeoutMs:0,retries:0}
  const allowIps = parseIpList(' 10.0.0.0/8，127.0.0.1\n2001:db8::/32; ::1 ')
  assert.deepEqual(allowIps, ['10.0.0.0/8','127.0.0.1','2001:db8::/32','::1'])
  assert.equal(checkService({...service,allowIps,denyIps:['10.0.10.21']},config),'')
  assert.equal(checkService({...service,allowIps:['0.0.0.0/0','::/0','::ffff:192.0.2.1/128']},config),'')
  for (const invalid of ['host.local','10.0.0.0/-1','10.0.0.0/33','::/129','::1//1','10.1.2.3/','::ffff:127.0.0.1/64']) {
    assert.match(checkService({...service,denyIps:['::1',invalid]},config), /黑名单第 2 项/)
  }
  assert.match(checkService({...service,allowIps:Array(257).fill('127.0.0.1')},config), /256/)
  assert.match(checkService({...service,llm:true},config), /推理/)
  assert.equal(checkService({...service,protocol:'h2c',llm:true},config),'')
})

test('routing summaries identify rewrites, default redirects and explicit codes', () => {
  assert.equal(routeBehavior({action:'proxy',rewritePrefix:'/v2'}),'代理 · 改写至 /v2')
  assert.equal(routeBehavior({action:'static',spa:true}),'静态目录 · SPA')
  assert.equal(routeBehavior({action:'redirect'}),'重定向 307')
  assert.equal(routeBehavior({action:'redirect',redirectCode:301}),'重定向 301')
})

test('same-site query forwarding survives editing and copying but cannot follow an action change', () => {
  const rule = {id:'slash',listenerId:'web',action:'redirect',host:'old.test',exactPath:true,
    pathPrefix:'/api',redirect:'/api/',redirectCode:301,redirectKeepQuery:true}
  const cfg = {...config,routes:[rule]}
  assert.equal(routeBehavior(rule),'重定向 301 · 保留原查询参数')
  assert.deepEqual(routeOptions(rule,true,false,[]),{exactPath:true,redirectKeepQuery:true})
  for (const redirectKeepQuery of [false,undefined])
    assert.deepEqual(routeOptions({...rule,redirectKeepQuery},true,false,[]),{exactPath:true})
  for (const action of ['proxy','static','aggregate','ai'])
    assert.equal(Object.hasOwn(routeOptions({...rule,action},true,false,[]),'redirectKeepQuery'),false)
  assert.deepEqual(routeOptions(rule,false,false,[]),{})
  const prefix = {...cfg,routes:[{...rule,exactPath:false}]}
  assert.match(checkListener({...listener,protocol:'tcp'},prefix,'web'),/保留原查询参数/)
  const copied = copySiteDraft(cfg,collectSites(cfg)[0],'new.test',true).routes[1]
  assert.equal(copied.host,'new.test')
  assert.equal(copied.redirectKeepQuery,true)
  assert.equal(copied.redirect,'/api/')
  copied.redirectKeepQuery = false
  assert.equal(rule.redirectKeepQuery,true)
})

test('AI routes keep their bindings and require one consumer credential, separate from provider secrets', () => {
  const ai = { id:'inference', action:'ai', policyIds:[], methods:[], query:{}, listenerId:'web' }
  const key = { id:'client', apiKeyEnv:'GATEPINE_KEY_CHAT' }
  assert.equal(aiApiPath('/'), '/v1/chat/completions')
  assert.equal(aiApiPath('/ai', 'models'), '/ai/v1/models')
  assert.equal(describeTarget(ai), 'AI 网关')
  assert.equal(routeBehavior(ai), '按模型别名分配')
  assert.throws(() => prepareRoutePolicy(config, ai), /API Key/)
  assert.throws(() => prepareRoutePolicy(config, ai, {...key, apiKeyEnv:'GATEPINE_AI_CHAT'}), /GATEPINE_KEY_/)
  const created = prepareRoutePolicy(config, ai, key)
  assert.equal(created.apiKeyEnv, key.apiKeyEnv)
  assert.deepEqual(ai.policyIds, [])
  const cfg = {...config, policies:[created, {id:'other',apiKeyEnv:'GATEPINE_KEY_SECOND'}], routes:[ai], aiTargets:[{routeId:ai.id}]}
  assert.equal(prepareRoutePolicy(cfg, {...ai, policyIds:['client']}), undefined)
  assert.throws(() => prepareRoutePolicy(cfg, ai, key), /占用/)
  assert.throws(() => prepareRoutePolicy(cfg, {...ai,policyIds:['client','other']}), /一种/)
  assert.throws(() => prepareRoutePolicy(cfg, {...ai,action:'proxy'}), /部署/)
  assert.throws(() => prepareRoutePolicy(cfg, {...ai,methods:['PATCH']}), /POST/)
  assert.throws(() => prepareRoutePolicy(cfg, {...ai,query:{x:'1'}}), /查询/)
  assert.match(checkListener({...listener,protocol:'tcp'},cfg,'web'), /AI 路由/)
})

test('service usage deduplicates routed deployments while keeping each deletion dependency', () => {
  const proxy = {id:'proxy', serviceId:'a', listenerId:'web'}
  const ai = {id:'ai', listenerId:'web'}
  const targets = ['a','b','a'].map((serviceId,i) => ({id:'t'+i,routeId:'ai',serviceId}))
  const refs = resourceLinks({...config,routes:[proxy, ai],aiTargets:targets})
  assert.deepEqual([...refs.perService.get('a')], [proxy, ai])
  assert.deepEqual([...refs.perService.get('b')], [ai])
  assert.deepEqual(refs.perListener.get('web'), [proxy,ai])
  assert.deepEqual(refs.byRoute.get('ai'), targets)
  assert.deepEqual(refs.byService.get('a'), [targets[0], targets[2]])
  assert.equal(resourceLinks(config).byRoute.size, 0)
})

test('all aggregate sources block deletion and multiple paths on one service count once', () => {
  const aggregate = {sources:[
    {name:'catalog',serviceId:'stable',path:'/items'},
    {name:'notice',serviceId:'stable',path:'/notice',required:false},
    {name:'extra',serviceId:'more',path:'/extra',required:false},
  ]}
  const route = {id:'home',action:'aggregate',listenerId:'web',aggregate,policyIds:[]}
  const cfg = {...config,routes:[route,split]}
  const links = resourceLinks(cfg)
  assert.deepEqual([...links.perService.get('stable')],[route,split])
  assert.deepEqual([...links.perService.get('more')],[route])
  assert.deepEqual(links.perListener.get('web'),[route,split])
  assert.equal(describeTarget(route),'catalog + notice + extra')
  assert.match(routeBehavior(route),/JSON 聚合.*3/)
  assert.throws(()=>prepareRoutePolicy(cfg,route),/JSON 聚合.*API Key/)
  const key = {id:'readers',apiKeyEnv:'GATEPINE_KEY_SHOP'}
  assert.equal(prepareRoutePolicy(cfg,route,key).apiKeyEnv,key.apiKeyEnv)
  for (const policy of [key,{id:'readers',consumers:[{id:'shop'}]}])
    assert.equal(prepareRoutePolicy({...cfg,policies:[policy]}, {...route,policyIds:['readers']}),undefined)
})

test('opted-in source ports conflict with every TCP listener but allow UDP and ordinary services', () => {
  const service = {...live,aggregatePaths:['/items'],endpoints:[{host:'192.0.2.8',port:8001}]}
  const draft = {...config,services:[service]}
  const candidate = {...listener,id:'other',port:8001,bind:'127.0.0.1'}
  for (const protocol of ['http','https','tls','tcp'])
    assert.match(checkListener({...candidate,protocol},draft), /聚合服务 stable/)
  assert.equal(checkListener({...candidate,protocol:'udp'},draft), '')
  assert.equal(checkListener(candidate,{...draft,services:[{...service,aggregatePaths:[]}]}), '')
})

test('consumer policies protect AI routes and conflict with other key sources on every route', () => {
  const policies = [
    {id:'alpha',consumers:[{id:'a'}]},
    {id:'beta',consumers:[{id:'b'}]},
    {id:'empty',consumers:[]},
    {id:'key',apiKeyEnv:'GATEPINE_KEY_OPS'},
  ]
  const cfg = {...config,policies}
  const rule = {action:'ai',methods:[],query:{},policyIds:['alpha','empty']}
  assert.equal(prepareRoutePolicy(cfg,rule),undefined)
  assert.throws(()=>prepareRoutePolicy(cfg,{...rule,policyIds:['empty']}),/API Key/)
  for (const action of ['ai','proxy','static','redirect']) {
    for (const id of ['beta','key']) {
      assert.throws(()=>prepareRoutePolicy(cfg,{...rule,action,policyIds:['alpha',id]}),/业务调用方/)
    }
  }
})

test('plugin checks also apply when editing a route instead of its policies', () => {
  const cfg = {...config,policies:[
    {id:'team',consumers:[{id:'reports'}]},
    {id:'external',plugin:{id:'auth',credential:'bearer'}},
    {id:'meter',plugin:{id:'usage',report:true}},
    {id:'duplicate',plugin:{id:'usage'}},
  ]}
  const ai = {action:'ai',methods:[],query:{},policyIds:['team','meter']}
  assert.equal(prepareRoutePolicy(cfg,ai),undefined)
  assert.throws(() => prepareRoutePolicy(cfg,{...ai,policyIds:['meter']}), /API Key/)
  assert.throws(() => prepareRoutePolicy(cfg,{...ai,policyIds:['team','external']}), /Bearer/)
  assert.throws(() => prepareRoutePolicy(cfg,{...ai,policyIds:['team','meter','duplicate']}), /本机插件/)
  for (const action of ['proxy','static','redirect']) {
    assert.equal(prepareRoutePolicy(cfg,{action,policyIds:['external']}),undefined)
    assert.throws(() => prepareRoutePolicy(cfg,{action,policyIds:['external','meter']}), /本机插件/)
  }
})
