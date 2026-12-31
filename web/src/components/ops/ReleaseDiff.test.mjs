import assert from 'node:assert/strict'
import test from 'node:test'
import { compareItems, compareConfigs, fieldLabel } from './ReleaseDiff.ts'

test('consumer rotation is visible as a localized field change without any key reference', () => {
  const policy = key => ({id:'rule',consumers:[{id:'tenant',keyEnvs:[key]}]})
  const {items} = compareItems([policy('GATEPINE_KEY_ONE')],[policy('GATEPINE_KEY_TWO')])
  assert.deepEqual(items[0].fields.map(fieldLabel),['业务调用方'])
  assert.doesNotMatch(JSON.stringify(items),/GATEPINE_KEY/)
  assert.equal(fieldLabel('trustedProxies'),'可信代理')
  assert.equal(fieldLabel('responseIdleMs'),'响应体空闲超时')
  assert.equal(fieldLabel('unknownOption'),'unknownOption')
})

test('compares the selected version against the draft, keeping only names and notes', () => {
  const before = [{id:'alpha',weight:1},{id:'beta',note:'旧说明'},{id:'delta'}]
  const selected = [{id:'alpha',weight:2},{id:'beta',note:'新说明'},{id:'gamma'}]
  const result = compareItems(before,selected)
  assert.deepEqual(result.counts,{added:1,removed:1,modified:2,same:0})
  assert.equal(result.total,3)
  assert.deepEqual(result.items.map(({id,change})=>[id,change]),[
    ['alpha','modified'],['beta','modified'],['gamma','added'],['delta','removed'],
  ])
  assert.equal(result.items[1].note,'新说明')
  assert.deepEqual(result.items[0].fields,['weight'])
  assert.deepEqual(result.items[1].fields,['note'])
  assert.equal('weight' in result.items[0],false)
})

test('change labels include added or deleted fields without their payloads', () => {
  const before=[{id:'orders',requestHeaders:{'X-Region':'alpha'},endpoints:['beta']}]
  const selected=[{id:'orders',requestHeaders:{'X-Region':'bravo'},allowIps:['example']}]
  const {items}=compareItems(before,selected)
  assert.deepEqual(items[0].fields,['requestHeaders','endpoints','allowIps'])
  assert.doesNotMatch(JSON.stringify(items),/alpha|beta|bravo|example/)
})

test('object order does not matter, endpoint and resource order do', () => {
  const a={id:'a',headers:{foo:'1',bar:'2'},policyIds:['one','two']}
  const b={id:'b',headers:{},policyIds:[]}
  const selected=[{...b,policyIds:null},{...a,headers:{bar:'2',foo:'1'}}]
  const result=compareItems([a,b],selected)
  assert.equal(result.reordered,true)
  assert.equal(result.counts.same,1)
  assert.equal(result.counts.modified,1)
  const changed=compareItems([a,b],[{id:'new'},{...a,policyIds:['two','one']},b])
  assert.equal(changed.reordered,false)
  assert.equal(changed.counts.modified,1)
})

test('old snapshots omit AI resources and unchanged empty groups', () => {
  const old = {routes:[],services:[],listeners:[],policies:[],certificates:[]}
  assert.deepEqual(compareConfigs(old,old),[])
  const next={...old,aiTargets:[{id:'chat'}]}
  const [row]=compareConfigs(next,old)
  assert.equal(row.key,'aiTargets')
  assert.equal(row.total,0)
  assert.equal(row.counts.removed,1)
  assert.equal(compareConfigs(old,next)[0].counts.added,1)
})
