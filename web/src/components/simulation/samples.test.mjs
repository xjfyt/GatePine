import test from 'node:test'
import assert from 'node:assert/strict'
import { displayTarget, exportSamples, hideQuery, importSamples, mergeSamples, sampleTarget, site } from './samples.ts'
import { clearSamples, useSamples } from './session.ts'

const sample = {
  listenerId:'web', host:'portal.example.com', method:'GET', path:'/api/orders',
  peerIp:'192.0.2.10', headers:{'x-region':'cn'}, query:{page:'2'},
}

test('single and paired redirect results hide query strings, including one-sided changes',()=>{
  const proxy = {action:'proxy',target:'catalog'}
  const fixed = {action:'redirect',target:'https://shop.test/path?private=test#section'}
  const kept = {action:'redirect',target:'/api/%3F/?private=test',redirectKeepQuery:true}
  assert.equal(displayTarget(proxy),'catalog')
  assert.equal(displayTarget(fixed),'https://shop.test/path')
  assert.equal(displayTarget(kept),'/api/%3F/')
  assert.equal(displayTarget({...kept,target:'/new/#fragment'}),'/new/')
  assert.equal(hideQuery(),false)
  assert.equal(hideQuery({before:proxy,after:proxy}),false)
  for (const [before,after] of [[proxy,kept],[fixed,proxy],[fixed,kept]])
    assert.equal(hideQuery({before,after}),true)
})

test('aggregate comparison preserves the difference between /home and /home? without saving raw query values',()=>{
  const paths=['/home','/home?','/home?&&']
  const rows=mergeSamples([],paths.map(path=>({...sample,...sampleTarget(path,{})})))
  assert.deepEqual(rows.map(row=>row.path),['/home','/home?'])
  assert.deepEqual(importSamples([],exportSamples(rows)),rows)
  assert.deepEqual(sampleTarget('/home?page=1',{lang:'zh'}),{path:'/home',query:{lang:'zh',page:'1'}})
  assert.throws(()=>sampleTarget('/home?page=1',{page:'2'}),/重复/)
  for (const path of ['/home??','/home?token=secret','/home?x?','/home?#'])
    assert.throws(()=>mergeSamples([],[{...sample,path,query:{}}]),/路径/)
  assert.throws(()=>mergeSamples([],[{...sample,path:'/home?'}]),/问号/)
})

test('keeps distinct routing conditions under one site and deduplicates identical imports',()=>{
  const list = mergeSamples([],[
    sample,
    {...sample,headers:{'X-Region':'cn'}},
    {...sample,peerIp:'198.51.100.1'},
    {...sample,listenerId:'tls'},
  ])
  assert.equal(list.length,3)
  assert.equal(site(list[0]),site(list[1]))
  assert.notEqual(site(list[1]),site(list[2]))
  const file = exportSamples(list)
  assert.deepEqual(importSamples([],file),list)
  assert.deepEqual(importSamples([list[0]],file),list)
  assert.deepEqual(Object.keys(JSON.parse(file)),['version','samples'])
  assert.notStrictEqual(list[0].headers,sample.headers)
})

test('preserves preflight and forwarded chains, separates query values, permits layer four',()=>{
  const cors = {
    ...sample,method:'OPTIONS',headers:{
      Origin:'https://portal.example.org',
      'Access-Control-Request-Method':'POST',
      'Access-Control-Request-Headers':'Content-Type, X-Region',
      'X-Forwarded-For':'192.0.2.12, 2001:db8::10',
    },
  }
  const [first,second,third] = mergeSamples([],[
    cors,
    {...sample,headers:{'content-length':'1024'},query:{lang:'zh',version:'1'}},
    {listenerId:'tcp',method:'',host:'',path:'/'},
  ])
  assert.equal(first.headers['access-control-request-method'],'POST')
  assert.equal(first.headers['x-forwarded-for'],'192.0.2.12, 2001:db8::10')
  assert.equal(second.headers['content-length'],'1024')
  assert.deepEqual(second.query,{lang:'zh',version:'1'})
  assert.equal(site(third),'tcp')
})

test('rejects unexpected fields and credentials without appending partial samples or exposing values',()=>{
  const list = mergeSamples([],[sample])
  for (const extra of [
    {body:'private'}, {config:{listeners:[]}}, {token:'private'}, {host:'user:private@test.example'},
    {path:'/orders?token=private'}, {method:'',query:{page:'1'}}, {peerIp:'192.0.2.1/private'},
    {headers:{Authorization:'private'}}, {headers:{cookie:'private'}}, {headers:{'x-api-key':'private'}},
    {headers:{'X-Region':'US','x-region':'cn'}}, {headers:{accept:'Bearer private'}},
    {headers:{origin:'https://test.example/?q=private'}}, {headers:{Accept:'ok\r\nprivate'}},
    {query:{access_token:'private'}}, {query:{v:null}}, {headers:null}, {query:[]},
  ]) {
    const text = JSON.stringify({version:1,samples:[{...sample,path:'/new'},{...sample,...extra}]})
    assert.throws(()=>importSamples(list,text),err=>/第 2 条/.test(err.message) && !err.message.includes('private'))
    assert.deepEqual(list,[sample])
  }
  for (const text of ['{', '[]', '{"version":2,"samples":[]}', JSON.stringify({version:1,samples:[sample],config:{}})])
    assert.throws(()=>importSamples(list,text))
})

test('limits file bytes, individual sample bytes and the merged collection',()=>{
  const full = mergeSamples([], Array.from({length:32},(_,i)=>({...sample,path:'/a/'+i})))
  assert.equal(full.length,32)
  assert.throws(()=>mergeSamples(full,[sample]),/32 条/)
  assert.throws(()=>mergeSamples([],[{...sample,path:'/'+'x'.repeat(32768)}]),/32 KiB/)
  assert.throws(()=>importSamples([],'松'.repeat(350000)),/1 MiB/)
  assert.throws(()=>importSamples([],exportSamples([])),/1 至 32/)
})

test('samples live only in one authenticated shell, delayed work cannot refill the next login',()=>{
  const account = {}
  const other = {}
  const book = useSamples(account)
  book.value = [sample]
  assert.equal(useSamples(account).value.length,1)
  assert.equal(useSamples(other).value.length,0)
  clearSamples(account)
  assert.equal(book.value.length,0)
  book.value = [sample]
  assert.equal(useSamples(account).value.length,0)
})
