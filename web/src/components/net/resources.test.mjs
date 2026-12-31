// Run with Node 24 using node --test src/components/net/resources.test.mjs
import assert from 'node:assert/strict'
import test from 'node:test'
import { address, collectSites, checkListener, checkService, validAddress, validSite } from './resources.ts'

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
