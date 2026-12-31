import test from 'node:test'
import assert from 'node:assert/strict'
import { siteChoices } from './site.ts'
import { catalog, checkList, scope, verifyGrant } from './grants.ts'

const host='orders.example.test'
const listeners = [
  {id:'web',protocol:'http',port:80,bind:'127.0.0.1'},
  {id:'tls',protocol:'https',port:443,certificateIds:['private']},
  {id:'db',protocol:'tcp',port:8080},
]
const route=(name,listenerId='web',action='proxy')=>({host:name,listenerId,action,note:'internal'})
const config={listeners,routes:[route(host),route(host,'tls')]}
const choice={listenerId:'web',host,port:80,protocol:'http'}
const grant = {id:'3'.repeat(32),listenerId:'web',host,createdBy:'admin',
  createdAt:'2027-01-01T00:00:00Z',expiresAt:'2027-01-01T00:05:00Z'}
const list = {revision:8,grants:[grant]}

test('the picker allows exact DNS scopes, normalizes names and rejects an entire mixed pair',()=>{
  const excluded=['*.example.test','*','', '127.0.0.1','[::1]','a..b','a.test..','_a.test','a.42','0x','a.0x123','a.0Xff','bad/host',
    'not a name','https://site.test','x'.repeat(64)+'.test']
  const routes=[route(host.toUpperCase()+'.'),route(host,'tls'),route(host,'tls','ai'),route(host,'tls','static'),
    route(host,'db'),route(host,'missing'),route('future.test','web','new'),route('future.test'),
    route(host),...excluded.map(name=>route(name))]
  assert.deepEqual(siteChoices({listeners,routes}),[choice])
  assert.deepEqual(siteChoices(config),[choice,{...choice,listenerId:'tls',protocol:'https',port:443}])
  assert.deepEqual(scope(choice,8),{baseRevision:8,listenerId:'web',host})
})

test('an external publish during loading requires a matching new list without touching the draft',async()=>{
  const current={revision:8,config,ready:true}
  const sequence=[{revision:7,grants:[]},current,list]
  const calls=[]
  const value=await catalog(async path=>{calls.push(path);return sequence.shift()},siteChoices)
  assert.deepEqual(calls,['/site-grants','/config','/site-grants'])
  assert.deepEqual(value,{...list,choices:siteChoices(config)})
  const same=await catalog(async path=>{assert.equal(path,'/site-grants');return list},siteChoices,value)
  assert.equal(same.choices,value.choices)
  for (const candidate of [{...current,revision:10},{...current,ready:false}])
    await assert.rejects(catalog(async path=>path==='/config'?candidate:list,siteChoices))
})

test('the returned credential is only eligible for display while listed on the expected revision and issuer',()=>{
  assert.equal(verifyGrant(list,grant,choice,8,'admin'),grant)
  for (const value of [{...list,revision:9},{...list,grants:[]},
    ...['id','host','listenerId','createdBy','expiresAt'].map(field=>({...list,grants:[{...grant,[field]:'other'}]}))])
    assert.throws(()=>verifyGrant(value,grant,choice,8,'admin'))
  assert.throws(()=>checkList({...list,grants:[grant,grant]}))
  assert.throws(()=>checkList({...list,grants:Array(65).fill(grant)}))
})
