import assert from 'node:assert/strict'
import test from 'node:test'
import {
  aliasCount, deploymentIssue, isLocal, keyName, providerOrigin, removeDeployment, routeOrigin,
  sameBackend, saveDeployment, serviceIssue, summarize,
} from './targets.ts'
import { presets, serviceFromPreset } from './presets.ts'

const local = {id:'local',protocol:'http',endpoints:[{host:'127.0.0.1',port:8010}],preserveHost:false,serverName:''}
const remote = {...local,id:'cloud',protocol:'https',endpoints:[{host:'llm.example.org',port:443}]}
const key = 'GATEPINE_AI_DEMO'
const route = {id:'chat',action:'ai',listenerId:'web',host:'127.0.0.1',policyIds:['auth']}
const config = {
  listeners:[{id:'web',protocol:'http',port:18081}], services:[local,remote], routes:[route],
  policies:[{id:'auth',apiKeyEnv:'GATEPINE_KEY_DEMO'}],
}
const target = {
  id:'primary',routeId:'chat',serviceId:'local',alias:'chat.bot',provider:'openai',
  model:'org/model:v2',keyEnv:'',basePath:'',priority:0,weight:1,maxConcurrency:0,rpm:0,
}

test('empty provider key requires every endpoint to be literal loopback', () => {
  const host = address => ({...local,endpoints:[{host:address,port:8000}]})
  for (const ip of ['127.255.0.2','::1','0:0:0:0:0:0:0:1','::ffff:127.0.0.2','::ffff:7f05:ffff']) {
    assert.ok(isLocal(host(ip)),ip)
  }
  for (const ip of ['127.1','127.000.0.1','::127.0.0.1','::ffff:128.0.0.1','::','localhost','[::1]']) {
    assert.ok(!isLocal(host(ip)),ip)
  }
  assert.equal(serviceIssue(local,''),'')
  assert.match(serviceIssue(remote,''),/密钥/)
  assert.match(serviceIssue({...remote,protocol:'http'},key),/HTTPS/)
  assert.match(serviceIssue({...remote,preserveHost:true},key),/Host/)
  assert.match(serviceIssue({...remote,serverName:'test.example.org'},key),/Host/)
  assert.match(serviceIssue({...local,endpoints:[...local.endpoints,...remote.endpoints]},key),/HTTPS/)
  assert.match(serviceIssue({...remote,endpoints:[...remote.endpoints,...local.endpoints]},key),/一个上游节点/)
})

test('provider reference and origin match runtime convention including explicit ports', () => {
  assert.equal(providerOrigin(remote),'https://llm.example.org:443')
  assert.equal(providerOrigin({...local,endpoints:[{host:'::1',port:3000}]}),'http://[::1]:3000')
  assert.equal(routeOrigin(config,route),'http://127.0.0.1:18081')
  assert.equal(routeOrigin(config,{...route,host:'*.example.org'}),'')
  assert.equal(routeOrigin(config,{...route,host:'::1'}),'http://[::1]:18081')
  assert.ok(keyName('GATEPINE_AI_'+'Z'.repeat(116)))
  for (const value of ['GATEPINE_KEY_USER','GATEPINE_AI_','GATEPINE_AI_lower','GATEPINE_AI_'+'Z'.repeat(117)]) {
    assert.ok(!keyName(value))
  }
})

test('deployment rejects unresolved references, invalid model names, paths and limits', () => {
  assert.equal(deploymentIssue(target,config),'')
  const change = edit => deploymentIssue({...target,...edit},config)
  for (const draft of [
    {alias:'x//y'}, {model:'./a'}, {model:'a/../b'}, {model:'y/'}, {model:'a'.repeat(129)}, {id:'.'},
    {routeId:'other'}, {serviceId:'other'}, {provider:'gemini'}, {provider:'xxx'},
    {basePath:'https://example.org/'}, {basePath:'/path/'}, {basePath:'/a//b'},
    {basePath:'/a/../b'}, {basePath:'/v%31'}, {basePath:'/v1%2Fapi'}, {basePath:'/a?b'},
    {rpm:1000001}, {weight:-1}, {priority:1.5}, {maxConcurrency:1025},
  ]) assert.ok(change(draft),JSON.stringify(draft))
  for (const basePath of ['/','/api/paas/v4','/v1/chat%20service']) assert.equal(change({basePath}),'')
  assert.equal(change({provider:'gemini',model:'chat-v1',rpm:1000000,maxConcurrency:1024,priority:1000,weight:0}),'')
  assert.match(deploymentIssue(target,{...config,policies:[]}),/API Key/)
  assert.match(deploymentIssue(target,{...config,aiTargets:Array(512).fill(target)}),/512/)
})

test('preset-generated HTTPS services have a fixed destination and no embedded credential', () => {
  assert.equal(new Set(presets.map(p => p.id)).size,presets.length)
  for (const preset of presets) {
    const id = 'ai-' + preset.id
    const service = serviceFromPreset(preset,id,'llm-main')
    assert.equal(serviceIssue(service,key),'')
    assert.equal(service.endpoints.length,1)
    assert.ok(providerOrigin(service).startsWith('https://'))
    assert.ok(preset.docs.startsWith('https://'))
    const next = {...target,serviceId:id,provider:preset.provider,model:'chat',basePath:preset.basePath,keyEnv:key}
    const saved = saveDeployment(config,next,service)
    assert.equal(deploymentIssue(next,saved,next.id),'')
    assert.equal(saved.services.at(-1).id,id)
    if (preset.workspace) {
      for (const workspace of ['','a/b','..','service.example','host:9000']) assert.equal(serviceFromPreset(preset,id,workspace),undefined)
    }
  }
})

test('deployment edits keep unrelated objects intact and never merge different routes', () => {
  const created = saveDeployment(config,target)
  assert.equal(config.aiTargets,undefined)
  assert.match(deploymentIssue(target,created),/占用/)
  const edited = saveDeployment(created,{...target,rpm:64})
  assert.equal(created.aiTargets[0].rpm,0)
  assert.equal(edited.aiTargets[0].rpm,64)
  assert.equal(edited.services,created.services)
  assert.deepEqual(removeDeployment(edited,target.id),config)
  assert.equal(aliasCount([target,{...target,id:'secondary'},{...target,routeId:'other'}]),2)
  assert.ok(sameBackend(target,{...target,alias:'beta',priority:2}))
  for (const edit of [{id:'new'},{provider:'anthropic'},{serviceId:'new'},{model:'other'},{basePath:'/v2'},{keyEnv:key}]) {
    assert.ok(!sameBackend(target,{...target,...edit}))
  }
})

test('runtime metrics aggregate only reported usage and keep attempts separate from errors', () => {
  const m = {requests:4,errors:1,active:1,limited:1,usageSamples:2,inputTokens:120,outputTokens:45}
  assert.deepEqual(summarize([m,m]),{requests:8,errors:2,active:2,limited:2,usageSamples:4,tokens:330})
  assert.equal(summarize([]).usageSamples,0)
})
