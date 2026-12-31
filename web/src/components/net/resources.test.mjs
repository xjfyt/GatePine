// Run with Node 24 using node --test src/components/net/resources.test.mjs
import assert from 'node:assert/strict'
import test from 'node:test'
import { address, collectSites, checkListener, checkService, validAddress, validSite, checkNote, parseIpList, routeBehavior } from './resources.ts'

const listener = { id: 'web', protocol:'http', bind:'0.0.0.0', port:8000, maxConnections:0, certificateIds:[] }
const config = { listeners:[listener], services:[], routes:[], certificates:[], policies:[] }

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
