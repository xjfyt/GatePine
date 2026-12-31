import test from 'node:test'
import assert from 'node:assert/strict'
import { renewalView } from './RenewalStatus.ts'

const now = Date.parse('2027-01-01T10:00:00Z')
const prior = minutes => new Date(now - minutes * 60_000).toISOString()
const base = {id:'demo',version:1,status:'not_due',revision:7,attemptedAt:prior(240),warning:false}
const view = changes => renewalView('demo',7,{...base,...changes},now)

test('an old successful check cannot validate a fresh certificate or another id',()=>{
  const history = view({revision:6,status:'deployed',lastVerifiedAt:prior(239),lastSuccessAt:prior(239)})
  assert.equal(history.title,'历史记录')
  assert.equal(history.report.historical,true)
  assert.match(history.notes[0],/其他版本/)
  for(const changes of [{id:'stale'},{status:'unavailable'},{version:2}]) {
    const row = view(changes)
    assert.equal(row.title,'报告不可用')
    assert.equal(row.report,undefined)
    assert.equal(row.attention,true)
  }
})

test('a scheduled or running check becomes overdue only beyond a 30-minute grace period',()=>{
  assert.equal(view({}).attention,false)
  assert.equal(view({nextCheckAt:prior(30)}).attention,false)
  assert.equal(view({nextCheckAt:prior(31)}).title,'检查逾期')
  assert.equal(view({status:'checking',attemptedAt:prior(5)}).title,'检查中')
  assert.equal(view({status:'checking',attemptedAt:prior(31)}).attention,true)
  assert.equal(view({warning:true}).title,'到期预警')
})

test('a historical handshake is separate from this cycle and a no-op can still be verified',()=>{
  const during = view({lastVerifiedAt:prior(480)})
  assert.equal(during.report.handshake,'本轮未验证')
  assert.equal(during.report.lastVerifiedAt,prior(480))
  for(const status of ['deployed','unchanged']) {
    const current = view({status,lastVerifiedAt:prior(238),lastSuccessAt:prior(238)})
    assert.equal(current.report.handshake,'本轮通过')
    assert.equal(current.report.deployment,status==='deployed'?'已发布':'无需发布')
  }
})

test('incomplete receipt cannot confirm a current revision or a fresh handshake',()=>{
  const missing = view({status:'unchanged',lastVerifiedAt:prior(480),lastSuccessAt:prior(240)})
  assert.equal(missing.report.handshake,'待确认')
  assert.equal(missing.attention,true)
  assert.equal(view({status:'deployed',revision:undefined}).title,'记录待核对')
})

test('TLS failure distinguishes an actual rollback from an uncertain outcome',()=>{
  for(const errorCode of ['tls_rollback','rollback_unconfirmed']) {
    const failed = view({status:'failed',errorCode,lastVerifiedAt:prior(380),nextCheckAt:prior(46)})
    assert.equal(failed.title,'检查失败')
    assert.equal(failed.attention,true)
    assert.equal(failed.report.deployment,errorCode==='tls_rollback'?'已回滚':'回滚待确认')
    assert.equal(failed.report.handshake,'本轮失败')
    assert.equal(failed.notes.length,2)
  }
  assert.equal(view({status:'failed',errorCode:'publish'}).report.deployment,'发布待确认')
})
