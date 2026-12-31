import assert from 'node:assert/strict'
import test from 'node:test'
import { checkOperation, reasonLength, submitOperation } from './Operation.ts'

const payload = { baseRevision:1, config:{routes:[]}, reason:'增补路由' }
const current = { revision:2, config:payload.config, ready:true }
const applied = { status:'applied', revision:2, currentRevision:2 }
function context(responses) {
  const calls = []
  return {
    ...structuredClone(current), revision:1, username:'lee', role:'admin', draftOwnerId:'account-a',
    calls,
    async api(path,method='GET',body) {
      calls.push([path,method,body])
      assert.ok(responses.length, 'unexpected extra request')
      const response = responses.shift()
      if (response instanceof Error) throw response
      return response
    },
  }
}
const lost = Object.assign(new Error('lost'), { status:0 })

test('reason length matches trimmed Unicode scalar counts instead of UTF-16 length', () => {
  assert.equal(reasonLength('   \n'),0)
  assert.equal(reasonLength(' 🪴 '),1)
  assert.equal(reasonLength('🍃'.repeat(300)),300)
  assert.equal(reasonLength('🍃'.repeat(300)+'松'),301)
})

test('normal submissions use independent 128-bit operation IDs with no extra reads', async () => {
  const ctx=context([current,current])
  const first=await submitOperation(ctx,payload)
  const next=await submitOperation(ctx,{baseRevision:1,revision:0,reason:'还原'})
  assert.equal(first.current,current)
  assert.equal(next.current,current)
  assert.deepEqual(ctx.calls.map(([path,method])=>[path,method]),[['/publish','POST'],['/rollback','POST']])
  for(const [,,body] of ctx.calls) assert.match(body.operationId,/^[a-f0-9]{32}$/)
  assert.notEqual(ctx.calls[0][2].operationId,ctx.calls[1][2].operationId)
  assert.equal('operationId' in payload,false)
})

test('lost publish response reads only the matching operation and verified applied config', async () => {
  const ctx=context([lost,applied,current])
  const result=await submitOperation(ctx,payload)
  assert.equal(result.current,current)
  assert.deepEqual(ctx.calls.slice(1).map(([path,method])=>[path,method]),[
    ['/operations/'+ctx.calls[0][2].operationId,'GET'],['/config','GET'],
  ])
})

test('manual rechecks do not resubmit, including status and config read failures', async () => {
  const ctx=context([new SyntaxError('truncated'),{status:'pending'},lost,{status:'unknown'},applied,lost,applied,current])
  let result=await submitOperation(ctx,payload)
  for (let i=0;i<4;i++) {
    assert.ok(result.recheck)
    result=await checkOperation(ctx,result.recheck)
  }
  assert.equal(result.current,current)
  assert.equal(ctx.calls.filter(([,method])=>method==='POST').length,1)
})

test('a later commit is never silently adopted, including after a successful lookup',async () => {
  for(const responses of [[lost,{status:'superseded',revision:2,currentRevision:3}],[lost,applied,{...current,revision:3}]]) {
    const result=await submitOperation(context(responses),payload)
    assert.equal(result.current,undefined)
    assert.equal(result.recheck,undefined)
    assert.match(result.blocked,/v2.*已被.*v3/)
  }
})
test('a different identity, role, base or draft cancels outstanding checks', async () => {
  for(const change of [ctx=>ctx.username='kai',ctx=>ctx.draftOwnerId='account-b',ctx=>ctx.role='viewer',
    ctx=>ctx.revision++,ctx=>ctx.config.routes.push({id:'new'})]) {
    const ctx=context([lost,{status:'pending'}])
    const {recheck}=await submitOperation(ctx,payload)
    change(ctx)
    assert.ok((await checkOperation(ctx,recheck)).blocked)
    assert.equal(ctx.calls.length,2)
  }
})

test('definitive client errors surface directly, terminal failure does not offer recheck', async () => {
  const err=Object.assign(new Error('outdated'),{status:409})
  const ctx=context([err])
  await assert.rejects(submitOperation(ctx,payload),e=>e===err)
  assert.equal(ctx.calls.length,1)
  const failed=context([lost,{status:'failed', currentRevision:1}])
  await assert.rejects(submitOperation(failed,payload),/未提交|失败/)
})
test('an edit while the confirmed config is being fetched is preserved', async () => {
  const ctx=context([])
  ctx.api=async path=>{
    if (path==='/publish') throw Object.assign(new Error('bad gateway'),{status:502})
    if (path.startsWith('/operations/')) return applied
    assert.equal(path,'/config')
    ctx.config.routes.push({id:'new'})
    return current
  }
  const result=await submitOperation(ctx,payload)
  assert.equal(result.current,undefined)
  assert.ok(result.blocked)
})

test('stale previews, viewer and dirty rollback cannot start a write',async()=>{
  const ctx=context([])
  assert.ok((await submitOperation(ctx,{...payload,baseRevision:0})).blocked)
  assert.ok((await submitOperation(ctx,{...payload,config:{routes:[{id:'changed'}]}})).blocked)
  ctx.dirty=true
  assert.ok((await submitOperation(ctx,{baseRevision:1,revision:0,reason:'还原'})).blocked)
  ctx.role='viewer'
  assert.ok((await submitOperation(ctx,payload)).blocked)
  assert.equal(ctx.calls.length,0)
})
