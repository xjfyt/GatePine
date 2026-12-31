import assert from 'node:assert/strict'
import test from 'node:test'
import { branch, filterLogs, rollouts } from './logFilter.ts'

const entry = { method:'GET', route:'catalog', status:200, durationMs:0.7, upstream:'svc.local:80' }
const rows = [
  { ...entry, status:503, durationMs:100 },
  { ...entry, status:403, durationMs:100, method:'POST' },
  { ...entry, status:404, durationMs:200, route:'old' },
  entry,
]
const notes = new Map([['catalog', '华东 · 商品 API']])
const all = { query:'', status:'all', method:'', minimumMs:0, slowestFirst:false }
const filtered = options => filterLogs(rows, notes, { ...all, ...options })

test('access logs use current notes without including configuration data in the export', () => {
  assert.deepEqual(filtered({ query:' 商品 api ', method:'POST' }), [rows[1]])
  assert.deepEqual(filtered({ query:'old' }), [rows[2]])
  assert.deepEqual(filtered({ query:'Svc.Local', status:'5' }), [rows[0]])
  assert.equal(filtered({ query:'503' })[0], rows[0])
  assert.equal('note' in rows[0], false)
})

test('status drilldown, inclusive duration filtering and stable ordering do not mutate the live window', () => {
  assert.deepEqual(filtered({ status:'4', minimumMs:100 }), [rows[1],rows[2]])
  assert.deepEqual(filtered({ status:'4', minimumMs:101 }), [rows[2]])
  assert.deepEqual(filtered({ status:'error', slowestFirst:true }), [rows[2],rows[0],rows[1]])
  assert.deepEqual(filtered({ status:'2', minimumMs:1 }), [])
  assert.deepEqual(filtered({}).map(row => row.status), [503,403,404,200])
  assert.deepEqual(filterLogs([],notes,all), [])
})

const route = { id:'catalog', action:'proxy', serviceId:'blue', canaryServiceId:'green', canaryPercent:20 }
const split = [
  {...entry, service:'blue', revision:3},
  {...entry, service:'green', revision:3, status:503},
  {...entry, service:'green', revision:2, status:503},
  {...entry, service:'green', revision:3, status:403, upstream:''},
  {...entry, revision:3, service:'renamed'},
  {...entry, service:'green', revision:3, route:'catalog-v2'},
  entry,
]
const scoped = options => filterLogs(split,notes,{...all,...options},new Map([['green','灰度服务']]),3)

test('exact service, route, version and destination constraints compose with error drilldown', () => {
  assert.deepEqual(scoped({service:'green', revision:'3', route:'catalog', withUpstream:true, status:'error'}),[split[1]])
  assert.deepEqual(scoped({revision:'0'}),[entry])
  assert.deepEqual(scoped({query:'v2', method:'GET', status:'error'}),[split[2]])
  assert.deepEqual(scoped({query:'灰度服务',route:'catalog'}),[split[1],split[3]])
  assert.deepEqual(scoped({query:'GREEN', revision:'2'}),[split[2]])
  assert.deepEqual(scoped({service:'Green'}),[])
})

test('canary analysis excludes older revisions, ambiguous services and pre-forward denials', () => {
  assert.equal(branch(split[0], route, 3),'primary')
  assert.equal(branch(split[1], route, 3),'canary')
  for (const i of [2,4,5,6]) assert.equal(branch(split[i], route, 3),undefined)
  assert.equal(branch({...split[0],revision:0},route,0),undefined)
  assert.deepEqual(rollouts(split,[route],3),[{
    route:'catalog', planned:20, total:2,
    primary:{service:'blue',requests:1,errors:0},
    canary:{service:'green',requests:1,errors:1},
  }])
  assert.deepEqual(rollouts(split,[{...route,canaryPercent:0}],3),[])
  assert.deepEqual(rollouts(split,[route],4),[])
  assert.deepEqual(rollouts([entry],[route],3),[])
})
