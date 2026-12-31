import test from 'node:test'
import assert from 'node:assert/strict'
import { setTimeout as wait } from 'node:timers/promises'
import { actionLabels, auditPath, auditReader, emptyFilter } from './AuditPage.ts'

const form = changes=>({...emptyFilter(),...changes})
const params = path=>Object.fromEntries(new URL(path,'http://localhost').searchParams)
const response = (name,source='identity')=>({
  items:[{id:source+':'+name,source,actor:'tester',action:'login',detail:String(name),createdAt:'2025-01-01T00:00:00.000Z'}],
  cursor:String(name),nextCursor:String(Number(name)+1),
})
const problem = status=>Object.assign(Error('error '+status), {status})

test('identity scope is part of the server query and reset retains it',()=>{
  assert.equal(auditPath(emptyFilter()),'/audit/page?limit=20')
  assert.deepEqual(params(auditPath(emptyFilter(true))),{source:'identity',limit:'20'})
  assert.deepEqual(params(auditPath(form({
    category:'key',source:'identity',action:'token.create',actor:' ops+2 ',q:' 100% 中文 &_# ',limit:100,
  }),'opaque+&')),{
    limit:'100',source:'identity',category:'key',action:'token.create',actor:'ops+2',q:'100% 中文 &_#',cursor:'opaque+&',
  })
  assert.equal(actionLabels(emptyFilter(true)).has('publish'),false)
  assert.deepEqual([...actionLabels(form({source:'config'})).keys()],['publish','certificate.import'])
  assert.equal(actionLabels(form({category:'user'})).get('oidc.denied'),'单点登录失败')
  assert.equal(actionLabels(form({category:'user'})).has('token.rotate'),false)
  for (const event of ['token.site.grant','token.site.revoke']) {
    assert.equal(actionLabels(form({category:'key'})).has(event),true)
    assert.equal(actionLabels(form({category:'user'})).has(event),false)
  }
  assert.deepEqual([...actionLabels(form({category:'denied'})).keys()],['login.denied','oidc.denied'])
})

test('keyword length counts Unicode characters, actor length counts bytes',()=>{
  assert.doesNotThrow(()=>auditPath(form({q:'🧭'.repeat(128),actor:'🧭'.repeat(128)})))
  assert.throws(()=>auditPath(form({q:'🧭'.repeat(129)})),/128/)
  assert.throws(()=>auditPath(form({actor:'🧭'.repeat(129)})),/512/)
  assert.throws(()=>auditPath(form({q:'a\tb'})),/控制字符/)
  assert.throws(()=>auditPath(form({q:'\tstart'})),/控制字符/)
  assert.throws(()=>auditPath(form({actor:'a\u0000b'})),/控制字符/)
  assert.deepEqual(params(auditPath(form({q:'   ',actor:' '}))),{limit:'20'})
})

test('local bounds account for clock changes, reject missing and reversed minutes',()=>{
  const before = process.env.TZ
  try {
    process.env.TZ='America/New_York'
    const from='2025-03-09T01:20', until='2025-03-09T03:40'
    assert.deepEqual(params(auditPath(form({from,until}))),{
      limit:'20',from:'2025-03-09T06:20:00.000Z',until:'2025-03-09T07:40:00.000Z',
    })
    for(const invalid of ['2025-03-09T02:30','2025-02-30T09:00','not-a-date']) {
      assert.throws(()=>auditPath(form({from:invalid})),/本地时间/)
    }
    assert.throws(()=>auditPath(form({from,until:from})),/晚于/)
    assert.throws(()=>auditPath(form({from:until,until:from})),/晚于/)
  } finally {
    if (before===undefined) delete process.env.TZ
    else process.env.TZ=before
  }
})

test('only one page of records and the latest 32 back cursors are retained',async ()=>{
  const calls=[]
  const reader=auditReader(async path=>{
    const options=params(path)
    calls.push(options)
    return response(Number(options.cursor || 1))
  })
  const filter=form({category:'key',q:'one'})
  await reader.refresh(filter)
  filter.q='two'
  for(let i=0;i<60;i++) await reader.move('next')
  assert.equal(reader.page.value.items.length,1)
  assert.equal(reader.page.value.number,61)
  assert.equal(reader.page.value.previous.length,32)
  assert.deepEqual(calls.at(-1),{limit:'20',category:'key',q:'one',cursor:'61'})
  for(let i=0;i<33;i++) await reader.move('previous')
  assert.equal(reader.page.value.number,29)
  assert.deepEqual(reader.page.value.previous,[])
  await reader.move('first')
  assert.equal(reader.page.value.number,1)
  assert.equal(calls.at(-1).cursor,'1')
  await reader.refresh(filter)
  assert.deepEqual(calls.at(-1),{limit:'20',category:'key',q:'two'})
  assert.deepEqual(reader.page.value.previous,[])
})

test('pending request never overwrites a newer query, cancellation or a newer failure',async ()=>{
  const calls=[]
  const reader=auditReader(()=>new Promise((resolve,reject)=>calls.push({resolve,reject})))
  const initial=reader.refresh(form())
  const newer=reader.refresh(form({q:'example'}))
  calls[1].resolve(response(10))
  await newer
  calls[0].resolve(response(1))
  await initial
  assert.equal(reader.page.value.cursor,'10')
  const old=reader.move('next')
  await reader.move('next')
  assert.equal(calls.length,3)
  const latest=reader.refresh(form({category:'key'}))
  calls[2].reject(problem(409))
  await old
  assert.equal(reader.failed.value,'')
  assert.equal(reader.loading.value,true)
  assert.equal(reader.page.value,undefined)
  reader.cancel()
  calls[3].resolve(response(2))
  await latest
  assert.equal(reader.loading.value,false)
  assert.equal(reader.page.value,undefined)
})

test('stale filters are cancelled before sending a request and invalid input stays local',async ()=>{
  const calls=[]
  const reader=auditReader(async path=>{calls.push(path);return response(1)})
  reader.refresh(form({q:'old'}),15)
  reader.refresh(form({q:'new'}),15)
  await wait(35)
  assert.deepEqual(calls,['/audit/page?limit=20&q=new'])
  await reader.refresh(form({q:'a'.repeat(129)}))
  assert.match(reader.failed.value,/128/)
  assert.equal(reader.page.value,undefined)
  reader.refresh(form(),10)
  reader.cancel()
  await wait(25)
  assert.equal(calls.length,1)
})

test('transient page failure retains rows and cursor, denied or expired view drops all rows',async ()=>{
  let failure
  const reader=auditReader(async path=>{
    if (failure) throw problem(failure)
    return response(Number(params(path).cursor || 1))
  })
  for(const status of [401,403,409]) {
    await reader.refresh(form())
    failure=503
    await reader.move('next')
    assert.equal(reader.page.value.number,1)
    assert.equal(reader.page.value.nextCursor,'2')
    assert.match(reader.failed.value,/503/)
    failure=undefined
    await reader.move('next')
    assert.equal(reader.failed.value,'')
    assert.equal(reader.page.value.number,2)
    failure=status
    await reader.move('previous')
    assert.equal(reader.page.value,undefined)
    if(status===409) assert.match(reader.failed.value,/刷新/)
    failure=undefined
  }
})

test('unexpected server scope or malformed response cannot surface on the identity page',async ()=>{
  const valid=response(1)
  for (const bad of [
    response(1,'config'), {...valid,items:Array(21).fill(valid.items[0])},
    {...valid,items:[{source:'identity'}]}, {...valid,cursor:''}, {...valid,nextCursor:1},
  ]) {
    const reader=auditReader(async ()=>bad)
    await reader.refresh(emptyFilter(true))
    assert.equal(reader.page.value,undefined)
    assert.match(reader.failed.value,/查询范围/)
  }
})

test('a successful stale page cannot recover a superseding error',async ()=>{
  const held=Promise.withResolvers()
  const reader=auditReader(path=>params(path).q ? Promise.reject(problem(503)) : held.promise)
  const old=reader.refresh(form())
  await reader.refresh(form({q:'new'}))
  held.resolve(response(1))
  await old
  assert.equal(reader.page.value,undefined)
  assert.match(reader.failed.value,/503/)
})
