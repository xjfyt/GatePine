import assert from 'node:assert/strict'
import test from 'node:test'
import { filterLogs } from './logFilter.ts'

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
