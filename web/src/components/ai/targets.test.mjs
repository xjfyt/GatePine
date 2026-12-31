import assert from 'node:assert/strict'
import test from 'node:test'
import {
  aliasCount, capabilityLabel, capabilityOptions, deploymentIssue, pruneCapabilities, responseAlternatives, togglePreview, isLocal, keyName, providerOrigin, removeDeployment, routeOrigin,
  sameBackend, saveDeployment, serviceIssue, summarize, scheduledAliases, schedule, quotaRows, quotaStatus, sameLimits, tasks, taskLabel,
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

test('AI deployments keep the endpoint authority even without a provider key', () => {
  for (const hostHeader of [{mode:'requestName'},{mode:'requestAuthority'},{mode:'fixed',value:'llm.example.org'}]) {
    assert.match(serviceIssue({...remote,hostHeader},key),/回源 Host.*目标节点/)
    assert.match(deploymentIssue(target,{...config,services:[{...local,hostHeader}]}),/回源 Host.*目标节点/)
  }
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

test('deployment accepts consumer authentication and rejects ambiguous auth policies', () => {
  const group = {id:'auth',apiKeyEnv:'',consumers:[{id:'orders',models:[],keyEnvs:['GATEPINE_KEY_APP'],rpm:60}]}
  const legacy = {id:'fallback',apiKeyEnv:'GATEPINE_KEY_OTHER'}
  const draft = {...config,routes:[{...route,policyIds:['auth','fallback']}]}
  const issue = (...policies) => deploymentIssue(target,{...draft,policies})
  assert.equal(issue(group),'')
  assert.equal(issue(group,{id:'fallback',apiKeyEnv:''}),'')
  assert.match(issue({...group,consumers:[]}),/API Key/)
  assert.match(issue(group,legacy),/只能/)
  assert.match(issue(group,{...group,id:'fallback'}),/只能/)
  assert.match(issue({...group,apiKeyEnv:legacy.apiKeyEnv}),/只能/)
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

test('legacy tasks remain compatible, Responses is opt-in per deployment', () => {
  assert.deepEqual(tasks(target),['chat','embeddings'])
  assert.deepEqual(tasks({...target,task:''}),['chat','embeddings'])
  assert.deepEqual(tasks({...target,task:'responses'}),['responses'])
  assert.equal(taskLabel({...target,task:'chat'}),'对话')
  for (const task of ['responses','embeddings','chat','']) {
    assert.equal(deploymentIssue({...target,task},config),'')
  }
  for (const provider of ['gemini','anthropic']) {
    const t = {...target,provider,model:'demo'}
    assert.deepEqual(tasks(t),['chat'])
    assert.equal(deploymentIssue({...t,task:'chat'},config),'')
    for (const task of ['embeddings','responses','invalid']) assert.ok(deploymentIssue({...t,task},config))
  }
})

test('TPM config accepts only integral limits, edits preserve the same counters', () => {
  for (const tpm of [0,1,1e9]) assert.equal(deploymentIssue({...target,tpm},config),'')
  for (const tpm of ['',-1,1e9+1,3.14,null,Infinity]) assert.ok(deploymentIssue({...target,tpm},config))
  const original = saveDeployment(config,target)
  assert.deepEqual(saveDeployment(original,{...target,tpm:0,task:''}),original)
  assert.ok(sameBackend(target,{...target,tpm:6,task:'responses'}))
  assert.ok(sameLimits(target,{...target,maxConcurrency:32,tpm:0}))
  for (const patch of [{maxConcurrency:1},{rpm:1},{tpm:1}]) assert.ok(!sameLimits(target,{...target,...patch}))
})

test('dispatch planning isolates route, alias, priority and task without reordering the config', () => {
  const rows = [
    {...target,id:'fallback',priority:10,task:'chat'},
    {...target,id:'embedding',task:'embeddings'},
    {...target,id:'specialist',task:'chat',weight:3},
    {...target,id:'legacy',weight:0},
    {...target,id:'state',task:'responses'},
    {...target,id:'other',routeId:'elsewhere'},
    {...target,id:'another',alias:'alternate'},
  ]
  const groups = scheduledAliases(rows)
  assert.equal(groups.length,3)
  assert.equal(groups[0].members.length,5)
  const planned = kind => schedule(groups[0].members,kind)
    .map(tier => [tier.priority,...tier.entries.map(e => [e.target.id,e.share])])
  assert.deepEqual(planned('chat'),[[0,['specialist',75],['legacy',25]],[10,['fallback',100]]])
  assert.deepEqual(planned('embeddings'),[[0,['embedding',50],['legacy',50]]])
  assert.deepEqual(planned('responses'),[[0,['state',100]]])
  assert.equal(groups[0].members[0].id,'fallback')
  assert.equal(rows[3].weight,0)
})

test('quota display distinguishes unknown, expired, unbounded and oversubscribed windows', () => {
  const row = {...target,rpm:10,tpm:100}
  const stats = {windowRequests:1,windowTokens:130,active:0,cooldownSeconds:0}
  assert.equal(quotaStatus(row),'等待指标')
  assert.equal(quotaStatus(row,{active:1}),'缺少窗口指标')
  assert.equal(quotaStatus(row,stats),'分钟 Token 已满')
  assert.equal(quotaStatus(row,{...stats,windowRequests:10}),'分钟请求 已满')
  assert.equal(quotaStatus(row,{...stats,cooldownSeconds:30}),'冷却 30 秒')
  assert.equal(quotaStatus(row,{...stats,active:32}),'并发 已满')
  assert.equal(quotaStatus(row,{...stats,windowTokens:0,windowRequests:0}),'')
  assert.equal(quotaStatus(target,stats),'')
  assert.equal(quotaRows(target,stats)[2].percent,undefined)
  assert.deepEqual(quotaRows(row,stats).map(x => x.percent),[0,10,130])
})

test('capability policy distinguishes legacy defaults and explicit base-only declarations', () => {
  const saved = saveDeployment(config,{...target,capabilities:[]})
  assert.deepEqual(saved.aiTargets[0].capabilities,[])
  assert.equal(saveDeployment(config,target).aiTargets[0].capabilities,undefined)
  assert.equal(capabilityLabel(target),'按协议默认行为')
  assert.equal(capabilityLabel(saved.aiTargets[0]),'仅基础非流式请求')
  assert.equal(capabilityLabel({...target,capabilities:['stream','tools']}),'流式输出 · 工具调用')
  assert.equal(saveDeployment(config,{...target,capabilities:null}).aiTargets[0].capabilities,undefined)
  for (const capabilities of [null,[],['stream','streamUsage'],['vision','jsonObject','tools','jsonSchema']]) {
    assert.equal(deploymentIssue({...target,capabilities},config),'')
  }
  for (const capabilities of ['tools',['tools','tools'],['future'],['streamUsage']]) {
    assert.ok(deploymentIssue({...target,capabilities},config))
  }
  const base = {...target,capabilities:['tools','stream','vision','streamUsage','jsonObject']}
  assert.deepEqual(pruneCapabilities({...base,task:'responses'}),['tools','stream','jsonObject'])
  assert.deepEqual(pruneCapabilities({...base,task:'embeddings'}),[])
  assert.deepEqual(pruneCapabilities({...base,provider:'anthropic'}),['tools','stream','vision','streamUsage'])
  assert.deepEqual(pruneCapabilities({...base,capabilities:['streamUsage','tools']}),['tools'])
  assert.equal(pruneCapabilities(target),undefined)
  assert.ok(deploymentIssue({...base,task:'responses'},config))
  assert.ok(deploymentIssue({...base,task:'embeddings'},config))
  assert.ok(deploymentIssue({...base,provider:'anthropic'},config))
  assert.equal(deploymentIssue({...base,provider:'anthropic',capabilities:['jsonSchema']},config),'')
})

test('capability preview recomputes shares and drops unsupported protocol combinations', () => {
  const primary = {...target,weight:2,capabilities:[]}
  const alternate = {...target,id:'alternate',weight:1,capabilities:['tools']}
  const third = {...target,id:'legacy',weight:3,provider:'anthropic'}
  const members = [primary,alternate,third]
  const preview = capability => schedule(members,'chat',capability).flatMap(tier =>
    tier.entries.map(entry => [entry.target.id,entry.share]))
  assert.deepEqual(preview('tools'),[['alternate',25],['legacy',75]])
  assert.deepEqual(preview('jsonObject'),[])
  assert.deepEqual(preview('streamUsage'),[['legacy',100]])
  assert.equal(preview('').length,3)
  assert.deepEqual(schedule(members,'embeddings','tools'),[])
  assert.deepEqual(members[0].capabilities,[])
})

test('Responses format and function declarations are explicit and task changes prune unsupported features', () => {
  const response = {...target,task:'responses'}
  const supported = ['stream','tools','jsonObject','jsonSchema']
  assert.deepEqual(capabilityOptions(response),supported)
  assert.deepEqual(capabilityOptions({...response,provider:'gemini'}),[])
  assert.equal(capabilityLabel(response),'文本 · 流式输出（默认）')
  assert.equal(capabilityLabel({...response,capabilities:null}),capabilityLabel(response))
  assert.equal(capabilityLabel({...response,capabilities:[]}),'仅基础非流式请求')
  assert.equal(capabilityLabel({...response,capabilities:['tools','jsonSchema']}),'函数调用 · JSON Schema')
  for (const capabilities of [undefined,null,[],...supported.map(k => [k]),supported]) {
    assert.equal(deploymentIssue({...response,capabilities},config),'')
    assert.deepEqual(saveDeployment(config,{...response,capabilities}).aiTargets[0].capabilities,capabilities ?? undefined)
  }
  for (const capabilities of [['stream','streamUsage'],['vision'],['tools','tools'],['jsonSchema','jsonSchema']]) {
    assert.ok(deploymentIssue({...response,capabilities},config))
  }
  const current = {...response,capabilities:[...supported,'streamUsage','vision']}
  assert.deepEqual(pruneCapabilities(current),supported)
  assert.deepEqual(pruneCapabilities({...current,task:'embeddings'}),[])
  assert.deepEqual(pruneCapabilities({...current,task:'chat',provider:'anthropic'}),
    ['stream','tools','jsonSchema','streamUsage','vision'])
})

test('Responses preview intersects requirements within one deployment before computing tier shares', () => {
  const base = {...target,task:'responses'}
  const members = [
    {...base,id:'default'}, {...base,id:'implicit',capabilities:null},
    {...base,id:'base',capabilities:[]},
    {...base,id:'schema',weight:3,capabilities:['jsonSchema']},
    {...base,id:'streaming',capabilities:['jsonSchema','stream']},
    {...base,id:'object',capabilities:['jsonObject']},
    {...base,id:'backup',priority:1,weight:11,capabilities:['stream','jsonSchema']},
    {...target,id:'chat',capabilities:['stream','jsonObject','jsonSchema']},
  ]
  const before = structuredClone(members)
  const view = requirements => schedule(members,'responses',requirements).map(tier =>
    [tier.priority,...tier.entries.map(e => [e.target.id,e.share])])
  assert.equal(view([])[0].length,7)
  assert.deepEqual(view(['jsonSchema']),[[0,['schema',75],['streaming',25]],[1,['backup',100]]])
  assert.deepEqual(view(['stream','jsonSchema']),[[0,['streaming',100]],[1,['backup',100]]])
  assert.deepEqual(view(['jsonObject']),[[0,['object',100]]])
  assert.deepEqual(view(['jsonObject','stream']),[])
  assert.deepEqual(view(['tools']),[])
  assert.deepEqual(schedule(members,'responses',['stream']).flatMap(tier => tier.entries.map(e=>e.target.id)),
    ['default','implicit','streaming','backup'])
  assert.deepEqual(members,before)
})

test('Responses functions need a single eligible deployment even after priority fallback', () => {
  const base = {...target,task:'responses'}
  const members = [
    base, {...base,id:'legacy',capabilities:null}, {...base,id:'base',capabilities:[]},
    {...base,id:'format',capabilities:['stream','jsonSchema']},
    {...base,id:'functions',capabilities:['tools','jsonSchema']},
    {...base,id:'object',weight:3,capabilities:['stream','tools','jsonObject']},
    {...base,id:'backup',priority:1,capabilities:['stream','tools','jsonSchema']},
    {...target,id:'chat',capabilities:['stream','tools','jsonSchema']},
  ]
  const before = structuredClone(members)
  const selected = Object.freeze(['tools','stream','jsonSchema'])
  const view = requirements => schedule(members,'responses',requirements).map(tier =>
    [tier.priority,...tier.entries.map(e => [e.target.id,e.share])])
  assert.deepEqual(view('tools'),[[0,['functions',25],['object',75]],[1,['backup',100]]])
  assert.deepEqual(view(selected),[[1,['backup',100]]])
  assert.deepEqual(view(togglePreview(selected,'jsonObject')),[[0,['object',100]]])
  assert.deepEqual(view(togglePreview(selected,'stream')),[[0,['functions',100]],[1,['backup',100]]])
  assert.deepEqual(members,before)
})

test('Responses alternatives only count candidates reached by the displayed preview change', () => {
  const base = {...target,task:'responses'}
  const members = [
    base, {...base,id:'implicit',capabilities:null},
    {...base,id:'format',capabilities:['stream','jsonSchema']},
    {...base,id:'alternate',priority:1,capabilities:['stream','jsonSchema']},
    {...base,id:'functions',capabilities:['tools','jsonSchema']},
    {...target,id:'chat',capabilities:['stream','tools','jsonSchema']},
  ]
  const selected = Object.freeze(['stream','tools','jsonSchema'])
  const before = structuredClone(members)
  assert.deepEqual(schedule(members,'responses',selected),[])
  const alternatives = responseAlternatives(members,selected)
  assert.deepEqual(alternatives,[{key:'stream',count:1},{key:'tools',count:2}])
  for (const {key,count} of alternatives) {
    const next = schedule(members,'responses',togglePreview(selected,key))
    assert.equal(next.flatMap(tier=>tier.entries).length,count)
  }
  assert.deepEqual(responseAlternatives(members,['tools']),[{key:'tools',count:5}])
  assert.deepEqual(responseAlternatives(members,['stream','tools','jsonObject']),[])
  assert.deepEqual(members,before)
})

test('preview controls select one format at a time and preserve stream dependencies', () => {
  const initial = Object.freeze(['vision','jsonSchema'])
  const streaming = togglePreview(initial,'streamUsage')
  assert.deepEqual(streaming,['vision','jsonSchema','stream','streamUsage'])
  assert.deepEqual(togglePreview(streaming,'stream'),initial)
  assert.deepEqual(togglePreview(streaming,'streamUsage'),[...initial,'stream'])
  const object = togglePreview(streaming,'jsonObject')
  assert.deepEqual(object,['vision','stream','streamUsage','jsonObject'])
  assert.deepEqual(togglePreview(object,'jsonSchema'),['vision','stream','streamUsage','jsonSchema'])
  assert.deepEqual(togglePreview(object,'jsonObject'),['vision','stream','streamUsage'])
  assert.deepEqual(togglePreview(['stream'],'streamUsage'),['stream','streamUsage'])
})
