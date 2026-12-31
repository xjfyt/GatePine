import test from 'node:test'
import assert from 'node:assert/strict'
import { collectSites, copySiteDraft, planSiteCopy } from './resources.ts'
import { siteCoverage, siteReadings, siteResources } from './siteInsight.ts'
import { failed } from '../overview/logFilter.ts'

const listener = { id:'web', protocol:'https', certificateIds:['default','exact'] }
const other = { ...listener, id:'internal', protocol:'http' }
const route = {
  id:'main', host:'app.example.org', listenerId:'web', pathPrefix:'/api',
  action:'proxy', serviceId:'api', canaryServiceId:'trial', canaryPercent:10,
  methods:['GET'], headers:{'X-Region':'site'}, query:{v:'2'}, priority:5,
  policyIds:['team','limits'], note:'业务接口', stripPrefix:true,
}
const cfg = {
  listeners:[listener,other],
  services:[{id:'api'},{id:'trial'},{id:'models'}],
  routes:[
    route,
    {...route,id:'ai',action:'ai',serviceId:'',canaryServiceId:'',canaryPercent:0,pathPrefix:'/models'},
    {id:'assets',host:route.host,listenerId:'web',action:'static',mount:'portal',policyIds:[]},
    {...route,id:'preview.example.org-r1',host:'*.example.org'},
    {...route,id:'catch-all',host:'*'},
    {...route,id:'private',host:'preview.example.org',listenerId:'internal'},
  ],
  certificates:[
    {id:'default',certFile:'default.pem',keyFile:'default.key'},
    {id:'exact',certFile:'exact.pem',keyFile:'exact.key'},
  ],
  policies:[{id:'team'},{id:'limits'}],
  aiTargets:[{id:'remote',routeId:'ai',serviceId:'models'}],
}
const source = collectSites(cfg)[0]
const snapshot = JSON.stringify(cfg)

test('copies the complete site from the draft with unique route IDs and shared resources', () => {
  const plan = planSiteCopy(cfg,source,' Preview.EXAMPLE.org. ')
  assert.equal(plan.host,'preview.example.org')
  assert.deepEqual(plan.overlaps,['*.example.org','*'])
  assert.deepEqual(plan.ids,['preview.example.org-r2','preview.example.org-r3','preview.example.org-r4'])
  assert.deepEqual(planSiteCopy(cfg,source,'deep.preview.example.org').overlaps,['*'])
  const result = copySiteDraft(cfg,source,plan.host,true)
  assert.equal(result.routes.length,cfg.routes.length+3)
  for (const field of ['services','certificates','listeners','policies','aiTargets'])
    assert.equal(result[field],cfg[field])
  assert.deepEqual(result.routes.slice(cfg.routes.length),
    source.routes.map((r,i)=>({...r,host:plan.host,id:plan.ids[i]})))
  const clone = result.routes[cfg.routes.length]
  clone.policyIds.reverse()
  clone.methods.push('HEAD')
  clone.headers['X-Region'] = 'new'
  clone.query.v = '3'
  assert.equal(JSON.stringify(cfg),snapshot)
  assert.equal(result.aiTargets.length,1)
  assert.equal(result.aiTargets[0].routeId,'ai')
})

test('a clone cannot introduce a wildcard, overwrite a site, or bypass confirmation', () => {
  for (const host of ['','*','https://other.test','*.test','10.0.0.1','[::1]','host:80','foo/bar','-invalid'])
    assert.throws(()=>planSiteCopy(cfg,source,host),/具体主机名/)
  assert.throws(()=>copySiteDraft(cfg,source,'App.EXAMPLE.org.',true),/已绑定/)
  assert.throws(()=>copySiteDraft(cfg,source,'api.example.org',false),/确认/)
  assert.throws(()=>planSiteCopy({...cfg,listeners:[]},source,'ok.test'),/入口已变更/)
  assert.throws(()=>planSiteCopy({...cfg,routes:cfg.routes.slice(1)},source,'ok.test'),/路由已变更/)
  assert.throws(()=>planSiteCopy({...cfg,routes:[...cfg.routes,...Array(32768).fill(cfg.routes[3])]},source,'ok.test'),/32768/)
  const long = 'x'.repeat(63)+'.example.org'
  assert.ok(planSiteCopy(cfg,source,long).ids.every(id=>id.length <= 64))
  assert.equal(JSON.stringify(cfg),snapshot)
})

test('site resource references separate AI deployments from the copy preview', () => {
  const assets = siteResources(source.routes,cfg)
  assert.deepEqual([...assets.services],['api','trial','models'])
  assert.deepEqual([...assets.folders],['portal'])
  assert.deepEqual([...assets.policies],['team','limits'])
  const planned = siteResources(source.routes,cfg,false)
  assert.deepEqual([...planned.services],['api','trial'])
  assert.deepEqual(planned.targets,[])
})

test('aggregate site copies retain shared services with independent source paths and live node data', () => {
  const sources = [{name:'items',serviceId:'api',path:'/items'},{name:'news',serviceId:'trial',path:'/news',required:false}]
  const rule = {id:'shop',host:route.host,listenerId:'web',action:'aggregate',aggregate:{sources},policyIds:['team']}
  const config = {...cfg,routes:[rule]}
  const [site] = collectSites(config)
  assert.deepEqual([...siteResources(site.routes,config,false).services],['api','trial'])
  const copy = copySiteDraft(config,site,'other.example.org',true)
  copy.routes[1].aggregate.sources[0].path='/later'
  assert.equal(rule.aggregate.sources[0].path,'/items')
  assert.equal(copy.services,config.services)
  const health = [{service:'trial',healthy:true},{service:'api',healthy:false},{service:'models',healthy:true}]
  const readings = siteReadings(site,config,1,{revision:1,logs:[],health},failed)
  assert.equal(readings.serving,1)
  assert.deepEqual(readings.nodes,health.slice(0,2))
})

test('receipt samples and service scheduling reflect only the selected published site and revision', () => {
  const metrics = {
    revision:8,
    logs:[
      {route:'private',revision:8,status:500,durationMs:500},
      {route:'main',revision:7,status:503,durationMs:400},
      {route:'main',status:500,durationMs:300},
      {route:'ai',revision:8,status:429,durationMs:5},
      {route:'main',revision:8,status:200,durationMs:50},
    ],
    health:[
      {service:'api',healthy:true,drain:true,inFlight:2}, {service:'trial',healthy:false},
      {service:'unrelated',healthy:false}, {service:'models',healthy:true},
    ],
    serviceLimits:[{service:'api',maxInFlight:3},{service:'unrelated',maxInFlight:5}],
  }
  assert.equal(siteReadings(source,cfg,7,metrics,failed),undefined)
  assert.equal(siteReadings(source,cfg,8,{...metrics,ready:false},failed),undefined)
  assert.equal(siteReadings(source,cfg,8,{...metrics,revision:undefined},failed),undefined)
  const result = siteReadings(source,cfg,8,metrics,failed)
  assert.equal(result.count,2)
  assert.equal(result.errors,1)
  assert.equal(result.latestError.status,429)
  assert.equal(result.slowestMs,50)
  assert.equal(result.serving,1)
  assert.equal(result.nodes[0].inFlight,2)
  assert.equal(result.nodes.length,3)
  assert.equal(result.limits.length,1)
  assert.equal(siteReadings(source,cfg,8,{...metrics,logs:[]},failed).slowestMs,null)
})

test('site error sample includes gRPC failures once, with status-only fallback for legacy logs', () => {
  const row = {route:'main',revision:8,status:200,durationMs:8}
  const rpcError = {...row,grpcStatus:'14'}
  const logs = [
    {...row,revision:7,grpcStatus:'3'}, {...row,route:'private',grpcStatus:'7'},
    row, {...row,grpcStatus:'0'}, rpcError, {...row,status:503,grpcStatus:'14'},
    {...row,grpcStatus:'missing'}, {...row,grpcStatus:'invalid'}, {...row,grpcStatus:'cancelled'},
    {...row,status:204,grpcStatus:'0'}, {...row,status:404},
  ]
  const result = siteReadings(source,cfg,8,{revision:8,logs,health:[]},failed)
  assert.equal(result.count,9)
  assert.equal(result.errors,7)
  assert.equal(result.latestError,rpcError)
})

const certs = [
  {id:'default',names:['*.example.org'],daysLeft:76,status:'valid',revision:8},
  {id:'exact',names:['APP.EXAMPLE.ORG'],daysLeft:2,status:'expiring',revision:8},
]
test('coverage follows exact then single-label wildcard and never promotes an expired certificate', () => {
  const check = host => siteCoverage(host,listener,cfg,cfg,8,certs)
  assert.match(check(route.host).text,/exact.*2 天/)
  assert.match(check('test.example.org').text,/default.*76 天/)
  assert.equal(check('*.example.org').state,'matched')
  assert.equal(check('example.org').state,'miss')
  assert.equal(check('deep.preview.example.org').state,'miss')
  assert.equal(check('*').state,'unknown')
  assert.equal(siteCoverage(route.host,other,cfg,cfg,8).state,'http')
  for (const status of ['expired','pending']) {
    const rows = [certs[0],{...certs[1],status}]
    assert.equal(siteCoverage(route.host,listener,cfg,cfg,8,rows).state,'invalid')
  }
})

test('pending file replacements, missing data and stale API responses do not inherit a valid badge', () => {
  const unknown = (draft, rows) => assert.equal(siteCoverage(route.host,listener,draft,cfg,8,rows).state,'unknown')
  for (const change of [{certFile:'different.pem'},{keyFile:'different.key'}])
    unknown({...cfg,certificates:[cfg.certificates[0],{...cfg.certificates[1],...change}]},certs)
  unknown(cfg,undefined)
  unknown(cfg,certs.slice(0,1))
  for (const change of [{revision:7},{revision:undefined},{status:'unavailable'}])
    unknown(cfg,[certs[0],{...certs[1],...change}])
})
