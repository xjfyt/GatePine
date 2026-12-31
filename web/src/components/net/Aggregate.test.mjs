import assert from 'node:assert/strict'
import test from 'node:test'
import { validAddress, validSite } from './resources.ts'
import {
  aggregateHostIssue, aggregateOptions, aggregatePathIssue, aggregateServiceIssue, blankAggregate, blankSource, withAggregatePaths,
} from './Aggregate.ts'

const endpoint = {host:'127.0.0.1', port:8100, weight:1, backup:false}
const service = {
  id:'shop', protocol:'http', endpoints:[endpoint], retries:0, preserveHost:false, llm:false,
  aggregatePaths:['/v1/catalog','/notice','/stock','/'],
}
const listeners = [{id:'web', protocol:'http', port:8080}, {id:'dns', protocol:'udp', port:8100}]
const catalog = {name:'catalog',serviceId:'shop',path:'/v1/catalog'}
const notice = {name:'notice',serviceId:'shop',path:'/notice',required:false}
const value = {sources:[catalog,notice]}
const routes = [{id:'home',aggregate:value}]
const check = (changes, linked = []) => aggregateServiceIssue({...service,...changes}, listeners, linked, validAddress)

test('aggregate hosts are exact before any case or trailing dot normalization', () => {
  for (const host of ['shop.example.org','Shop','192.0.2.2','[::1]','::1'])
    assert.equal(aggregateHostIssue(host,validSite),'')
  for (const host of ['','*','*.example.org','shop.','shop:443','[::1]:443','K.example.org'])
    assert.ok(aggregateHostIssue(host,validSite),host)
})

test('ordinary services do not acquire aggregate fields and path edits leave the original intact', () => {
  const {aggregatePaths, ...ordinary} = service
  assert.deepEqual(withAggregatePaths(ordinary,' \n'),ordinary)
  assert.deepEqual(withAggregatePaths(service,''),ordinary)
  assert.deepEqual(withAggregatePaths(ordinary,'/v1/catalog\r\n /notice \n\n/stock\n/'),service)
  assert.equal(check({aggregatePaths:undefined,protocol:'tcp',preserveHost:true,retries:1}), '')
  assert.equal(check({},routes),'')
  assert.match(check({aggregatePaths:['/v1/catalog']},routes),/home.*\/notice/)
  assert.match(check({aggregatePaths:undefined},routes),/home.*\/v1\/catalog/)
  assert.equal(aggregatePaths.length,4)
})

test('path permissions are canonical, bounded, exact and independent of route prefixes', () => {
  for (const path of ['/', '/items/v2-CAT.1_~', '/'+'a'.repeat(255)]) assert.equal(aggregatePathIssue(path),'')
  for (const path of ['','a','//foo','/a//b','/a/','/./x','/a/..','/%61','/a?','/a#x','/目录','/a b','/'+'a'.repeat(256)]) {
    assert.ok(aggregatePathIssue(path),path)
    assert.ok(check({aggregatePaths:[path]}),path)
  }
  assert.match(check({aggregatePaths:['/a','/a']}),/重复/)
  const paths = Array.from({length:16},(_,i)=>'/item/'+i)
  assert.equal(check({aggregatePaths:paths}),'')
  assert.match(check({aggregatePaths:[...paths,'/extra']}),/16/)
})

test('only enabled services need fixed unicast addresses, distinct TCP ports and HTTPS names', () => {
  for (const host of ['127.0.0.1','::1','::ffff:192.0.2.5','2001:db8::1','ff::1'])
    assert.equal(check({endpoints:[{...endpoint,host}]}),'',host)
  for (const host of ['localhost','0.0.0.1','224.0.0.1','255.255.255.255','::','ff02::1','::ffff:0.0.0.1','::ffff:ff00:1'])
    assert.match(check({endpoints:[endpoint,{...endpoint,host}]}),/节点 2.*IP/,host)
  for (const protocol of ['tcp','udp','h2c']) assert.match(check({protocol}),/HTTP/)
  for (const change of [{retries:1},{preserveHost:true},{llm:true}]) assert.ok(check(change))
  assert.match(check({protocol:'https'}),/校验名/)
  assert.equal(check({protocol:'https',serverName:'shop.example.org'}),'')
  assert.match(check({endpoints:[{...endpoint,port:8080}]}),/端口.*web/)
})

test('custom Host requires withdrawing aggregate permissions before switching', () => {
  for (const change of [{preserveHost:true},{hostHeader:{mode:'requestName'}},{hostHeader:{mode:'requestAuthority'}},
    {hostHeader:{mode:'fixed',value:'shop.example.org'}}]) {
    assert.match(check(change),/回源 Host.*目标节点/)
    assert.equal(check({...change,aggregatePaths:undefined}),'')
    assert.throws(()=>aggregateOptions(value,[{...service,...change}]),/回源 Host.*目标节点/)
  }
})

test('aggregate drafts and saved sources are independent and omitted defaults stay effective', () => {
  const draft = blankAggregate()
  assert.deepEqual(draft,{timeoutMs:1000,sources:[blankSource(),blankSource()]})
  draft.sources[0].name = 'catalog'
  assert.equal(draft.sources[1].name,'')
  const saved = aggregateOptions(value,[service])
  assert.deepEqual(saved,{exactPath:true,methods:['GET'],aggregate:value})
  saved.aggregate.sources[1].required = true
  assert.equal(notice.required,false)
  for (const timeoutMs of [50,5000]) {
    const full = {timeoutMs,sources:[catalog,notice,{...catalog,name:'stock',path:'/stock'},{...catalog,name:'a'.repeat(32),path:'/'}]}
    assert.deepEqual(aggregateOptions(full,[service]).aggregate,full)
  }
})

test('invalid budgets, missing grants, duplicates and all-optional sources cannot be saved', () => {
  for (const timeoutMs of [0,49,5001,50.5,'',NaN,null])
    assert.throws(()=>aggregateOptions({...value,timeoutMs},[service]),/超时/)
  for (const sources of [[],[catalog],Array(5).fill(catalog)])
    assert.throws(()=>aggregateOptions({sources},[service]),/2.*4/)
  assert.throws(()=>aggregateOptions(value,[]),/源 1.*服务/)
  assert.throws(()=>aggregateOptions(value,[{...service,aggregatePaths:['/v1/catalog']}]),/源 2.*许可/)
  const changed = fields => aggregateOptions({sources:[catalog,{...notice,...fields}]},[service])
  assert.throws(()=>changed({name:'catalog'}),/名称.*重复/)
  assert.throws(()=>changed({path:catalog.path}),/服务.*路径.*重复/)
  assert.throws(()=>changed({required:'false'}),/必需/)
  for (const name of ['A','_gateway','a-b','1a','a'.repeat(33)]) assert.throws(()=>changed({name}),/名称/)
  assert.throws(()=>aggregateOptions({sources:[{...catalog,required:false},notice]},[service]),/必需/)
})
