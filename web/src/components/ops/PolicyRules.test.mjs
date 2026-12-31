// Run from web/ with Node 24 using node --test src/components/ops/PolicyRules.test.mjs
import assert from 'node:assert/strict'
import test from 'node:test'
import { parseAddresses, corsDraft, corsFields, corsConflict, removesRequiredAuth, headerRows, headerFields, policyTerms,
  authConflict, consumerRows, consumerFields, ConsumerIssue, pluginDraft, pluginFields, pluginConflict,
  selectBindings, bindingChanges, policyOrder, aggregatePolicyIssue } from './PolicyRules.ts'

test('an authenticated AI route retains a keyed policy after edits or unbinding', () => {
  const next={id:'key',apiKeyEnv:'GATEPINE_KEY_CHAT'}
  const policies=new Map([['key',next],['secondary',next],['limits',{apiKeyEnv:''}]])
  const ai={action:'ai',policyIds:['key','limits']}
  assert.equal(removesRequiredAuth(ai,policies,next,false),true)
  assert.equal(removesRequiredAuth(ai,policies,{...next,apiKeyEnv:''},true),true)
  assert.equal(removesRequiredAuth(ai,policies,next,true),false)
  assert.equal(removesRequiredAuth({...ai,policyIds:['key','secondary']},policies,next,false),false)
  assert.equal(removesRequiredAuth({...ai,action:'proxy'},policies,next,false),false)
  assert.equal(removesRequiredAuth({...ai,policyIds:['limits']},policies,{id:'limits',apiKeyEnv:''},false),false)
})

const spa = 'https://app.example.org'
const dev = 'http://localhost:8080'
const admin = 'https://admin.example.org:8443'
const empty = { corsOrigin: '', corsOrigins: [], corsHeaders: [], corsCredentials: false, corsMaxAge: 0 }
const draft = { mode: 'specific', origins: spa, headers: '', credentials: false, maxAge: 0 }
// All validation failures must be actionable by the Chinese console.
const validation = { name: 'Error', message: /\p{Script=Han}/u }

const customer = {id:'orders',note:'订单',keyEnvs:['GATEPINE_KEY_APP','GATEPINE_KEY_APP_V2'],rpm:60,models:['team/model:1']}
const callerPolicy = {id:'teams',apiKeyEnv:'',consumers:[customer]}
const caller = consumerRows([customer])[0]

test('shared policy edits preserve aggregate credentials, immutable headers and plugin budget', () => {
  const route={action:'aggregate',policyIds:['teams']}
  const policies=new Map([['teams',callerPolicy]])
  assert.equal(removesRequiredAuth(route,policies,callerPolicy,false),true)
  assert.equal(removesRequiredAuth(route,policies,{id:'teams'},true),true)
  assert.equal(removesRequiredAuth(route,policies,{id:'teams',apiKeyEnv:'GATEPINE_KEY_SHOP'},true),false)
  for (const name of ['Content-Type','CONTENT-encoding','Cache-Control','content-Length','Transfer-Encoding']) {
    assert.match(aggregatePolicyIssue({responseHeaders:{[name]:'value'}}), /响应头/)
    assert.match(aggregatePolicyIssue({removeResponseHeaders:[name]}), /响应头/)
  }
  assert.match(aggregatePolicyIssue({requestHeaders:{'x-env':'test'}}),/请求头/)
  assert.match(aggregatePolicyIssue({removeRequestHeaders:['x-env']}),/请求头/)
  assert.equal(aggregatePolicyIssue({responseHeaders:{'x-env':'test'},removeResponseHeaders:['x-other']}),'')
  for (const plugin of [{},{timeoutMs:0},{timeoutMs:500}]) {
    assert.match(aggregatePolicyIssue({plugin},500),/小于/)
    assert.equal(aggregatePolicyIssue({plugin},501),'')
  }
  assert.match(aggregatePolicyIssue({plugin:{timeoutMs:1000}}),/1000/)
})

test('plugin binding defaults to no credentials and edits cannot mutate the source policy', () => {
  const off = pluginDraft()
  assert.equal(pluginFields(off,false), undefined)
  assert.equal(pluginFields({...off,id:'auth',credential:'bearer',report:true},true), undefined)
  assert.deepEqual(pluginFields(pluginDraft({id:'auth'}), false),
    {id:'auth', credential:'none', timeoutMs:0, report:false})
  const before = Object.freeze({id:'meter-1',timeoutMs:500,credential:'',report:true})
  const draft = pluginDraft(before)
  assert.equal(pluginFields(draft,true).credential, 'none')
  draft.id = 'auth-2'
  draft.credential = 'bearer'
  draft.timeoutMs = 350
  assert.deepEqual(pluginFields(draft,false), {id:'auth-2',credential:'bearer',timeoutMs:350,report:true})
  assert.equal(before.id,'meter-1')
  assert.equal(before.credential,'')
})

test('bearer opt-in requires a non-AI route, and a second plugin is rejected even for the same ID', () => {
  const draft = pluginDraft({id:'auth',credential:'bearer'})
  assert.throws(() => pluginFields(draft,true),/AI/)
  const auth = {plugin:pluginFields(draft,false)}
  assert.equal(pluginConflict(auth, auth), true)
  assert.equal(pluginConflict(auth, {plugin:{id:'other'}}), true)
  assert.equal(pluginConflict(auth, callerPolicy), false)
  assert.equal(pluginConflict(callerPolicy, auth), false)
  const ai = {action:'ai',policyIds:['teams']}
  assert.equal(removesRequiredAuth(ai, new Map([['teams',callerPolicy]]), {...auth,id:'teams'},true),true)
})

test('plugin form rejects paths, ambiguous credentials, malformed switches and invalid deadlines', () => {
  const valid = pluginDraft({id:'Ab0_-'.repeat(6)+'v1', timeoutMs:5000})
  for (const timeoutMs of [0,1,5000]) assert.equal(pluginFields({...valid,timeoutMs},false).timeoutMs, timeoutMs)
  for (const invalid of [
    ...['','x'.repeat(33),'a.b','..','a/b','a\\b','a b','凭据','a\n','K',123].map(id => ({id})),
    ...[-1,5001,0.5,NaN,'',null].map(timeoutMs => ({timeoutMs})),
    {credential:'Bearer'}, {credential:'token'}, {report:1}, {report:'false'},
  ]) assert.throws(() => pluginFields({...valid,...invalid},false), validation)
})

test('binding multiple displayed routes leaves hidden rows and existing policy positions intact', () => {
  const current = Object.freeze(['a','hidden'])
  const page = [{id:'a'},{id:'b'},{id:'c'}]
  const chosen = selectBindings(current, page, true)
  assert.deepEqual(chosen,['a','hidden','b','c'])
  assert.deepEqual(selectBindings(chosen, page, true),chosen)
  assert.deepEqual(bindingChanges(current,chosen),{added:['b','c'],removed:[]})
  const unbound = selectBindings(chosen, page, false)
  assert.deepEqual(unbound,['hidden'])
  assert.deepEqual(bindingChanges(current,unbound),{added:[],removed:['a']})
  const order = Object.freeze(['headers','auth','cors'])
  assert.equal(policyOrder(order,'auth',true),order)
  assert.equal(policyOrder(order,'test',false),order)
  assert.deepEqual(policyOrder(order,'auth',false),['headers','cors'])
  assert.deepEqual(policyOrder(order,'rate',true),['headers','auth','cors','rate'])
})

test('caller quotas round trip and disabled limits do not expand legacy policy payloads', () => {
  assert.equal(caller.maxConcurrency,0)
  assert.equal(caller.tpm,0)
  const limited = {...customer,maxConcurrency:1_000_000,tpm:4_294_967_295}
  const [row] = consumerRows([limited])
  assert.deepEqual(consumerFields([row], '',0),[limited])
  assert.deepEqual(consumerFields([{...row,maxConcurrency:0,tpm:0}], '',0),[customer])
  assert.deepEqual(consumerFields([{...row,tpm:0}], '',0),[{...customer,maxConcurrency:1_000_000}])
  assert.deepEqual(consumerFields([{...row,maxConcurrency:0}], '',0),[{...customer,tpm:4_294_967_295}])
})

test('caller edits preserve the source, normalize lists and support overlapping rotation keys', () => {
  assert.deepEqual(consumerRows(), [])
  assert.deepEqual(consumerFields([caller], '', 0), [customer])
  const [draft] = consumerRows([customer])
  draft.keyEnvs = 'GATEPINE_KEY_APP_V2， GATEPINE_KEY_APP_V3\n'
  draft.models = 'chat\n team/model:1, embedding_2027'
  assert.deepEqual(consumerFields([draft], '', 0), [{
    ...customer, keyEnvs:['GATEPINE_KEY_APP_V2','GATEPINE_KEY_APP_V3'], models:['chat','team/model:1','embedding_2027'],
  }])
  assert.equal(customer.keyEnvs[0],'GATEPINE_KEY_APP')
  assert.deepEqual(customer.models,['team/model:1'])
  assert.deepEqual(consumerFields([{...caller,note:'',models:'',rpm:0}], '', 0), [
    {id:'orders', keyEnvs:customer.keyEnvs, models:[], rpm:0},
  ])
})

test('caller groups and single-key policies cannot share a route or leave an AI route unprotected', () => {
  const key = {id:'teams',apiKeyEnv:'GATEPINE_KEY_APP'}
  const blank = {id:'teams',apiKeyEnv:''}
  const ai = {action:'ai',policyIds:['teams']}
  for (const [a,b,conflict] of [
    [key,key,false],[key,{...key,apiKeyEnv:'GATEPINE_KEY_OTHER'},true],
    [key,callerPolicy,true],[blank,callerPolicy,false],[callerPolicy,callerPolicy,true],
  ]) {
    assert.equal(authConflict(a,b),conflict)
    assert.equal(authConflict(b,a),conflict)
  }
  assert.equal(removesRequiredAuth(ai,new Map([['teams',key]]),callerPolicy,true),false)
  const map = new Map([['teams',callerPolicy]])
  assert.equal(removesRequiredAuth(ai,map,key,true),false)
  assert.equal(removesRequiredAuth(ai,map,callerPolicy,false),true)
  assert.equal(removesRequiredAuth(ai,map,blank,true),true)
  assert.throws(() => consumerFields([caller], key.apiKeyEnv,0),validation)
})

test('invalid callers report the correct row without including supplied credentials', () => {
  const errors = [
    {id:'orders'}, {id:'.'}, {id:'..'}, {id:'a'.repeat(65)}, {id:'无效'}, {note:'\n'}, {note:'\u2028'}, {note:'a'.repeat(513)},
    {keyEnvs:''}, {keyEnvs:'GATEPINE_KEY_APP'}, {keyEnvs:'GATEPINE_KEY_B,GATEPINE_KEY_B'},
    {keyEnvs:'GATEPINE_KEY_'}, {keyEnvs:'GATEPINE_KEY_' + 'A'.repeat(116)},
    {keyEnvs:'paste-test-do-not-echo'}, {keyEnvs:'GATEPINE_AI_PROVIDER'},
    {keyEnvs:Array.from({length:5},(_,n) => 'GATEPINE_KEY_' + n).join(',')},
    {rpm:-1},{rpm:1.2},{rpm:1_000_001},{rpm:NaN},{rpm:''},
    ...[-1,1.1,1_000_001,'',NaN].map(maxConcurrency => ({maxConcurrency})),
    ...[-1,0.7,4_294_967_296,'',Infinity].map(tpm => ({tpm})),
    ...['org//model','/','..','a/./b','x..y','a b','a,a',',','x'.repeat(129),
      Array.from({length:129},(_,n)=>String(n)).join(',')].map(models => ({models})),
  ]
  for (const item of errors) {
    const next = {...caller,id:'portal',keyEnvs:'GATEPINE_KEY_PORTAL',...item}
    assert.throws(() => consumerFields([caller,next], '',0), error => {
      assert.ok(error instanceof ConsumerIssue)
      assert.equal(error.index,1)
      assert.doesNotMatch(error.message,/paste-test-do-not-echo/)
      assert.match(error.message,/第 2 项/)
      return true
    })
  }
})

test('consumer group and total capacity include the edited group exactly once', () => {
  const group = Array.from({length:64}, (_,n) => ({...caller,id:'u'+n,keyEnvs:'GATEPINE_KEY_' + n}))
  group[0] = {
    id:'a'.repeat(64), note:'😀'.repeat(512), rpm:1_000_000,
    keyEnvs:Array.from({length:4},(_,n) => 'GATEPINE_KEY_' + 'A'.repeat(114) + n).join(','),
    models:Array.from({length:128},(_,n) => 'x'.repeat(125) + n).join(','),
  }
  assert.equal(consumerFields(group,'',960).length,64)
  assert.throws(() => consumerFields(group,'',961), /1024/)
  assert.throws(() => consumerFields([...group,caller],'',0), /64/)
})

test('IP lists trim, split by mixed separators and deduplicate in original order', () => {
  const text = '  2001:db8::/48, 192.0.2.1  ::1\r\n192.0.2.1，10.0.0.0/8\n'
  for (const label of ['IP 白名单', 'IP 黑名单']) {
    assert.deepEqual(parseAddresses(text, label), ['2001:db8::/48', '192.0.2.1', '::1', '10.0.0.0/8'])
    assert.deepEqual(parseAddresses('  \n', label), [])
  }
})

test('address and prefix boundaries apply to both IP families', () => {
  const valid = ['0.0.0.0/0', '192.0.2.1/32', '::/0', '2001:db8::1/128', '::ffff:192.0.2.1']
  assert.deepEqual(parseAddresses(valid.join('\n'), 'IP 白名单'), valid)
  for (const item of [
    'host.example', '127.0.0', '192.0.2.256', '001.0.0.1', '192.0.2.1:8080',
    '192.0.2.1/33', '192.0.2.1/', '192.0.2.1/8/9', '[::1]', '2001:::1', '::1/129', '::1/-1',
  ]) {
    assert.throws(() => parseAddresses('192.0.2.2,' + item, 'IP 黑名单'), validation, item)
  }
})

test('address cap counts unique entries in each list independently', () => {
  const entries = Array.from({ length: 256 }, (_, i) => '10.0.0.' + i)
  for (const label of ['IP 黑名单', 'IP 白名单']) {
    assert.deepEqual(parseAddresses([...entries, entries[0]].join(','), label), entries)
    assert.throws(() => parseAddresses([...entries, '10.0.1.1'].join(','), label), validation)
  }
})

test('legacy single-origin, wildcard and disabled policies retain their wire format', () => {
  for (const [corsOrigin, mode] of [['', 'off'], ['*', 'all'], [spa, 'specific']]) {
    const state = corsDraft({ corsOrigin })
    assert.equal(state.mode, mode)
    assert.deepEqual(corsFields(state), { ...empty, corsOrigin })
  }
})

test('mixed separators round-trip exact origins and normalized header names', () => {
  const fields = corsFields({
    mode: 'specific', origins: ' ' + spa + '，' + dev + '\r\n' + admin,
    headers: 'X-Team, Content-Type\nX-Trace，X-Request-ID', credentials: true, maxAge: 86400,
  })
  assert.deepEqual(fields, {
    corsOrigin: '', corsOrigins: [spa, dev, admin],
    corsHeaders: ['x-team', 'content-type', 'x-trace', 'x-request-id'],
    corsCredentials: true, corsMaxAge: 86400,
  })
  assert.deepEqual(corsFields(corsDraft(fields)), fields)
  assert.deepEqual(corsFields({ ...draft, origins: '  ' + spa + '  ' }), { ...empty, corsOrigin: spa })
})

test('disabling CORS removes all stale origin, header, credentials and age settings', () => {
  assert.deepEqual(corsFields({ ...draft, mode: 'off', origins: spa + ',' + dev,
    headers: 'X-Team', credentials: true, maxAge: 60 }), empty)
})

test('wildcard origins are explicit and never permit credentialed requests', () => {
  assert.deepEqual(corsFields({ ...draft, mode: 'all' }), { ...empty, corsOrigin: '*' })
  assert.throws(() => corsFields({ ...draft, mode: 'all', credentials: true }), validation)
  for (const origins of ['*', spa + ', *']) {
    for (const credentials of [false, true]) {
      assert.throws(() => corsFields({ ...draft, origins, credentials }), validation, origins)
    }
  }
})

test('specific origins must be unique canonical HTTP(S) origins without paths', () => {
  for (const origins of [
    '', spa + '/', spa + '/v1', spa + '?a=b', spa + '#fragment', spa + ':443',
    'http://example.org:80', 'file:///tmp', 'https://*.example.org', 'https://user@example.org',
    'https://Example.org', 'example.org', spa + ', ' + spa,
  ]) {
    assert.throws(() => corsFields({ ...draft, origins }), validation, origins)
  }
})

test('CORS accepts up to 64 unique origins and 64 preflight headers independently', () => {
  const origins = Array.from({ length: 64 }, (_, i) => 'https://app-' + i + '.example.org')
  const headers = Array.from({ length: 64 }, (_, i) => 'x-field-' + i)
  const cap = { ...draft, origins: origins.join('\n'), headers: headers.join(',') }
  assert.deepEqual(corsFields(cap), { ...empty, corsOrigins: origins, corsHeaders: headers })
  assert.throws(() => corsFields({ ...cap, origins: cap.origins + ',' + spa }), validation)
  assert.throws(() => corsFields({ ...cap, headers: cap.headers + ',x-extra' }), validation)
})

test('CORS applies the 512-character limit to each serialized origin', () => {
  const origin = 'https://' + Array(8).fill('a'.repeat(62)).join('.') + 'b'
  assert.equal(origin.length, 512)
  assert.equal(corsFields({ ...draft, origins: origin }).corsOrigin, origin)
  assert.deepEqual(corsFields({ ...draft, origins: spa + ',' + origin }).corsOrigins, [spa, origin])
  assert.throws(() => corsFields({ ...draft, origins: origin + 'b' }), validation)
})

test('preflight headers reject duplicates ignoring case and malformed field names', () => {
  const long = 'x'.repeat(128)
  assert.deepEqual(corsFields({ ...draft, headers: long }).corsHeaders, [long])
  for (const headers of ['X-Team, x-team', 'X-Team\nX-Team', 'X Team', 'X-Team: demo', 'X/Team', '*', long + 'x']) {
    assert.throws(() => corsFields({ ...draft, headers }), validation, headers)
  }
})

test('max age accepts only whole seconds from zero through one day', () => {
  for (const maxAge of [0, 1, 86400]) assert.equal(corsFields({ ...draft, maxAge }).corsMaxAge, maxAge)
  for (const maxAge of [-1, 0.1, 86401, NaN]) {
    assert.throws(() => corsFields({ ...draft, maxAge }), validation, String(maxAge))
  }
})

test('CORS compatibility compares sets and preserves the source arrays', () => {
  const a = { ...empty, corsOrigins: [spa, dev], corsHeaders: ['X-Team', 'X-Locale'], corsMaxAge: 30 }
  const b = { ...a, corsOrigins: [dev, spa], corsHeaders: ['x-locale', 'x-team'] }
  const before = structuredClone([a, b])
  for (const other of [b, empty, { corsOrigin: '' }]) {
    assert.equal(corsConflict(a, other), false)
    assert.equal(corsConflict(other, a), false)
  }
  assert.equal(corsConflict({ corsOrigin: spa }, { ...empty, corsOrigins: [spa] }), false)
  for (const diff of [
    { corsOrigins: [spa, admin] }, { corsHeaders: ['x-team'] },
    { corsMaxAge: 0 }, { corsCredentials: true }, { corsOrigin: '*', corsOrigins: [] },
  ]) {
    assert.equal(corsConflict(a, { ...b, ...diff }), true)
    assert.equal(corsConflict({ ...b, ...diff }, a), true)
  }
  assert.deepEqual([a, b], before)
})

test('header drafts do not mutate the policy, normalize names and keep explicit empty values', () => {
  const set = {'X-Zone': 'east', 'X-Comment': ''}
  const remove = ['X-Old']
  const rows = headerRows(set, remove)
  rows[0].value = 'west'
  rows[2].name = 'X-Trace'
  assert.deepEqual(set, {'X-Zone': 'east', 'X-Comment': ''})
  assert.deepEqual(remove, ['X-Old'])
  assert.deepEqual(headerFields(rows, '请求头'), {
    set: {'x-zone': 'west', 'x-comment': ''}, remove: ['x-trace'],
  })
  assert.deepEqual(headerFields(headerRows({}), '响应头'), {set: {}, remove: []})
  assert.deepEqual(headerFields(headerRows({}, ['Server']), '响应头'), {set: {}, remove: ['server']})
})

test('a header can only appear once per direction, regardless of case or operation order', () => {
  const conflict = headerRows({'X-Test':'one'}, ['x-TEST'])
  for (const rows of [conflict, [...conflict].reverse()]) {
    assert.throws(() => headerFields(rows, '请求头'), /请求头第 2 项不能同时设置和删除 x-test/)
  }
  for (const rows of [headerRows({'X-Test':'A','x-test':'B'}), headerRows({}, ['X-Test','x-test'])]) {
    assert.throws(() => headerFields(rows, '响应头'), /响应头第 2 项名称重复/)
  }
})

test('protected names cannot be modified, additional response controls cannot be removed', () => {
  for (const name of ['AUTHORIZATION', 'X-API-Key', 'Set-Cookie', 'Vary', 'Connection',
    'X-Real-IP', 'x-Forwarded-Host', 'access-control-allow-origin', 'Content-Length']) {
    assert.throws(() => headerFields(headerRows({[name]: 'x'}), '请求头'), /不能改写/)
    assert.throws(() => headerFields(headerRows({}, [name]), '响应头'), /不能改写/)
  }
  for (const name of ['Content-Encoding', 'Content-Type', 'Content-Range', 'grpc-status', 'Grpc-Message',
    'grpc-status-details-bin', 'Location', 'Cache-Control', 'WWW-Authenticate', 'Retry-After']) {
    assert.throws(() => headerFields(headerRows({}, [name]), '响应头'), /不能删除/)
  }
  assert.deepEqual(headerFields(headerRows({'Cache-Control': 'no-store'}), '响应头').set, {'cache-control':'no-store'})
})

test('each direction accepts 32 sets plus 32 removals, with independent caps', () => {
  const set = Object.fromEntries(Array.from({length:32}, (_, i) => ['x-field-' + i, String(i)]))
  const remove = Array.from({length:32}, (_, i) => 'x-old-' + i)
  assert.deepEqual(headerFields(headerRows(set, remove), '响应头'), {set,remove})
  assert.throws(() => headerFields(headerRows({...set, other:'extra'}, remove), '响应头'), /最多设置 32 项/)
  assert.throws(() => headerFields(headerRows(set, [...remove, 'other']), '响应头'), /最多删除 32 项/)
})

test('names are ASCII tokens, values are bounded by UTF-8 bytes', () => {
  const name = 'x'.repeat(128)
  const value = '中'.repeat(1365) + 'a'
  assert.deepEqual(headerFields(headerRows({[name]:value}), '请求头').set, {[name]:value})
  for (const invalid of ['', 'ABC：', 'X name', 'X-K', name+'x', 'x/a']) {
    assert.throws(() => headerFields(headerRows({}, [invalid]), '请求头'), /名称无效/)
  }
  for (const invalid of [value+'a', 'value\r\n', 'a\x00', 'a\x7f']) {
    assert.throws(() => headerFields(headerRows({[name]:invalid}), '请求头'), validation)
  }
})

test('policy search includes notes and header names but never header values', () => {
  const p = {id:'gateway', apiKeyEnv:'', allowIps:[], requestHeaders:{'x-team':'internal'}, responseHeaders:{}}
  const terms = policyTerms({...p, note:'订单团队', removeRequestHeaders:['x-client'], removeResponseHeaders:['server']})
  for (const term of ['gateway','订单团队','x-team','x-client','server']) assert.ok(terms.includes(term))
  assert.ok(!terms.includes('internal'))
  assert.ok(policyTerms(p).includes('gateway'))
  assert.ok(policyTerms({...p,plugin:{id:'team-auth'}}).includes('team-auth'))
  const callers = policyTerms({...p,...callerPolicy})
  for (const term of ['orders','订单','team/model:1']) assert.ok(callers.includes(term))
  assert.ok(!callers.includes(customer.keyEnvs[0]))
})
