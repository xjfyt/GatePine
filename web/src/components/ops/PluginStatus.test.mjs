import assert from 'node:assert/strict'
import test from 'node:test'
import { authorizations, draftEntries, readPlugins, reports, selectPlugins } from './PluginStatus.ts'

const config = {
  policies:[
    {id:'first', plugin:{id:'Meter'}, apiKeyEnv:'never-copy-this'},
    {id:'other'}, {id:'second', plugin:{id:'Meter'}}, {id:'third', plugin:{id:'meter'}},
  ],
  routes:[{id:'store',policyIds:['other','first']}, {id:'products',policyIds:['first']}],
}
const draft = {
  policies:[{id:'first', plugin:{id:'next'}}],
  routes:[{id:'local',policyIds:['first']}],
}
const snapshot = {
  enabled:true, revision:8, capacity:512, evictions:1,
  rows:[
    {id:'Meter',configured:true,sampled:false},
    {id:'meter',configured:true,sampled:true,denied:3,inFlight:1},
    {id:'old',configured:false,sampled:true,reportPending:1,reportFailed:1},
  ],
}
const open = () => false
function context({current=config, revision=8, dirty=false, metrics=snapshot, live={revision:8,config}}={}) {
  const calls = []
  const ctx = {
    config:current, dirty, revision,
    async api(path) {
      calls.push(path)
      if (path === '/metrics/plugins') return metrics
      if (path !== '/config') throw Error('unexpected request')
      if (live instanceof Error) throw live
      return live
    },
  }
  return {ctx,calls}
}

test('disabled and historical-only views never fetch an unnecessary config', async () => {
  for (const metrics of [{...snapshot, enabled:false, rows:[]}, {...snapshot, rows:snapshot.rows.slice(-1)}]) {
    const {ctx,calls} = context({dirty:true,metrics})
    const status = await readPlugins(ctx,open)
    assert.equal(status.enabled,metrics.enabled)
    assert.equal(status.entries.length,metrics.rows.length)
    assert.equal(status.entries[0]?.bindings,undefined)
    assert.deepEqual(calls,['/metrics/plugins'])
  }
})

test('clean published version uses local IDs, preserving case, multiple policies and unbound policies', async () => {
  const {ctx,calls} = context()
  const status = await readPlugins(ctx,open)
  assert.deepEqual(calls,['/metrics/plugins'])
  assert.equal(status.revision,8)
  assert.equal(status.sampled,2)
  assert.equal(status.evictions,1)
  assert.deepEqual(status.entries[0].bindings,[{policy:'first',routes:['store','products']},{policy:'second',routes:[]}])
  assert.deepEqual(status.entries[1].bindings,[{policy:'third',routes:[]}])
  assert.equal(status.entries[2].bindings,undefined)
  assert.ok(!JSON.stringify(status).includes('never-copy-this'))
})

test('a local draft or a stale page cannot replace published references', async () => {
  for (const options of [{dirty:true},{revision:7}]) {
    const {ctx,calls} = context({current:draft,...options})
    const before = structuredClone(ctx.config)
    const status = await readPlugins(ctx,open)
    assert.deepEqual(calls,['/metrics/plugins','/config'])
    assert.deepEqual(status.entries[0].bindings[0].routes,['store','products'])
    assert.deepEqual(ctx.config,before)
    assert.deepEqual(draftEntries(ctx.config),[{id:'next',bindings:[{policy:'first',routes:['local']}]}])
    assert.ok(!JSON.stringify(status).includes('local'))
  }
})

test('a publish racing the metrics read or a denied config read hides references, retaining counters', async () => {
  for (const live of [{revision:9,config}, Error('denied')]) {
    const {ctx} = context({dirty:true,live})
    const status = await readPlugins(ctx,open)
    assert.ok(status.notice.includes('隐藏策略和路由'))
    assert.ok(status.entries.every(entry => entry.bindings === undefined))
    assert.equal(status.entries[2].sample.reportPending,1)
  }
})

test('closing the dialog cancels follow-up work and a metrics error is never interpreted as zero', async () => {
  const {ctx,calls} = context({dirty:true})
  assert.equal(await readPlugins(ctx,() => true),undefined)
  assert.deepEqual(calls,['/metrics/plugins'])
  ctx.api = async () => { throw Error('metrics offline') }
  await assert.rejects(readPlugins(ctx,open),/metrics offline/)
})

test('search covers routes and policy IDs, distinguishing held slots and failures from ordinary denials', async () => {
  const {ctx} = context()
  const {entries} = await readPlugins(ctx,open)
  const ids = (filter, query='') => selectPlugins(entries,query,filter).map(item => item.id)
  assert.deepEqual(ids('active'),['meter','old'])
  assert.deepEqual(ids('removed'),['old'])
  assert.deepEqual(ids('unseen',' SeConD '),['Meter'])
  assert.deepEqual(ids('all','PRODUCTS'),['Meter'])
  assert.deepEqual(ids('all','meter'),['Meter','meter'])
  assert.deepEqual(ids('issues'),['old'])
  assert.equal(authorizations.rejected,'本机输入拒绝')
  assert.equal(authorizations.denied,'插件拒绝')
  assert.equal(reports.failed,'未确认')
})
