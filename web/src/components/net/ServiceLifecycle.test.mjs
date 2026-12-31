import assert from 'node:assert/strict'
import test from 'node:test'
import { address, checkService } from './resources.ts'
import { allocation, hostSelection, hostSummary, publishedHealth, serviceDraft } from './ServiceLifecycle.ts'

const config = { services:[], routes:[] }
const a = { host:'a', port:8000, weight:3, backup:false }
const b = { host:'::1', port:8080, weight:1, backup:false }
const service = {
  id:'orders', protocol:'https', endpoints:[a,b], healthPath:'/ready',
  serverName:'origin.example.org', timeoutMs:0, retries:1, preserveHost:true, llm:true,
}
const check = (opts) => checkService({ ...service, ...opts }, config)

test('attempt deadlines use the effective total on every protocol, including defaults', () => {
  for (const protocol of ['http','https','h2c','tcp','udp']) {
    const opts = { protocol, healthPath:'', serverName:'', llm:false, preserveHost:false, retries:0 }
    for (const attemptTimeoutMs of [undefined,0,1,30000]) assert.equal(check({...opts, attemptTimeoutMs}), '')
    for (const attemptTimeoutMs of [30001,-1,1.2,'',NaN])
      assert.match(check({...opts, attemptTimeoutMs}), /单次超时/)
    assert.equal(check({...opts, timeoutMs:5000, attemptTimeoutMs:5000}), '')
    assert.match(check({...opts, timeoutMs:5000, attemptTimeoutMs:5001}), /5000/)
  }
})

test('probe authorities are independent of the TLS name and require an HTTP probe', () => {
  for (const healthHost of ['', 'ready.example.org', 'app_1:444', '192.0.2.10:1', '[::1]', '[2001:db8::3]:65535'])
    assert.equal(check({healthHost}), '')
  for (const healthHost of ['[127.0.0.1]', '::1', '[::1', 'bad..name', 'host:', 'host:0', 'host:65536',
    'a:b', 'user@host', 'host:80/ready', 'https://a', 'host?q', 'host#anchor', 'x\ny', '-a', '*.org'])
    assert.match(check({healthHost}), /探活主机/)
  for (const protocol of ['tcp','udp','https'])
    assert.match(check({protocol, llm:false, healthHost:'a', healthPath:protocol === 'tcp' ? 'tcp' : ''}), /探活主机/)
})

test('Host choices round-trip legacy settings and keep a fixed value only in the editor when inactive', () => {
  const old = { ...service, healthHost:'ready.example.org' }
  const plain = { ...old, preserveHost:false }
  const exact = { ...plain, hostHeader:{mode:'requestAuthority'} }
  const name = { ...plain, hostHeader:{mode:'requestName'} }
  const fixed = { ...plain, hostHeader:{mode:'fixed',value:'Tier_2.example.org:8443'} }
  for (const [source, mode, hint] of [
    [old, 'preserve', '回源 Host · 客户端 Host（默认端口可能省略）'],
    [exact, 'preserve', '回源 Host · 客户端 Host（保留显式默认端口）'],
    [plain, 'node', ''],
    [name, 'requestName', '回源 Host · 客户端主机名'],
    [fixed, 'fixed', '回源 Host · Tier_2.example.org:8443'],
  ]) {
    assert.equal(hostSelection(source).mode,mode)
    assert.equal(hostSelection(source).keepDefaultPort,source===exact)
    assert.equal(hostSummary(source),hint)
    const edited = { ...source, note:'仅改备注' }
    assert.deepEqual(serviceDraft(edited,'/ready',''),edited)
  }
  const choice = hostSelection(fixed)
  for (const [mode,expected] of [['node',plain],['requestName',name],['preserve',old],['fixed',fixed]]) {
    choice.mode = mode
    assert.deepEqual(serviceDraft(fixed,'/ready','',choice),expected)
  }
  for (const protocol of ['tcp','udp']) {
    const draft = serviceDraft({...fixed,protocol},'/ready','',choice)
    assert.ok(!('hostHeader' in draft))
    assert.equal(draft.preserveHost,false)
  }
  assert.deepEqual(serviceDraft(plain,'/ready','',choice),fixed)
  assert.equal(fixed.hostHeader.value,'Tier_2.example.org:8443')
})

test('only an explicit port choice upgrades preserveHost, inactive switches do not affect the draft', () => {
  const selection = hostSelection(service)
  const exact = { ...service, preserveHost:false, hostHeader:{mode:'requestAuthority'} }
  const draft = (base = service) => serviceDraft(base,'/ready','',selection)
  selection.keepDefaultPort = true
  assert.deepEqual(draft(),exact)
  for (const protocol of ['tcp','udp']) {
    const stream = draft({ ...exact, protocol })
    assert.equal(stream.preserveHost,false)
    assert.ok(!('hostHeader' in stream))
  }
  assert.deepEqual(draft(),exact)
  selection.mode = 'node'
  assert.deepEqual(draft(exact),{ ...service, preserveHost:false })
  selection.mode = 'requestName'
  assert.deepEqual(draft(exact),{ ...service, preserveHost:false, hostHeader:{mode:'requestName'} })
  selection.mode = 'fixed'
  selection.value = 'app.test:443'
  assert.deepEqual(draft(exact),{ ...service, preserveHost:false, hostHeader:{mode:'fixed',value:'app.test:443'} })
  selection.mode = 'preserve'
  assert.deepEqual(draft(),exact)
  selection.keepDefaultPort = false
  assert.deepEqual(draft(exact),service)
})

test('Host overrides allow ordinary inference proxies and enforce strict, mutually exclusive fields', () => {
  const name = {mode:'requestName'}
  const exact = {mode:'requestAuthority'}
  const fixed = {mode:'fixed',value:'origin.example.org'}
  for (const hostHeader of [name,exact,fixed]) {
    for (const protocol of ['http','https','h2c'])
      assert.equal(check({protocol,serverName:'',preserveHost:false,hostHeader}), '')
    for (const protocol of ['tcp','udp'])
      assert.match(check({protocol,llm:false,healthPath:'',serverName:'',preserveHost:false,hostHeader}), /回源 Host/)
    assert.match(check({hostHeader}), /回源 Host/)
  }
  for (const hostHeader of [null,{},false,'fixed',{mode:'requestname'},{mode:'requestauthority'},
    {...name,value:''},{...exact,value:''},{...exact,value:'host.test'},{...exact,extra:true},{...fixed,extra:true}])
    assert.match(check({preserveHost:false,hostHeader}), /Host/)
})

test('fixed Host allows a literal DNS name or IP, an optional port and no URI syntax', () => {
  const fixed = value => check({preserveHost:false,hostHeader:{mode:'fixed',value}})
  const max = ['a'.repeat(63),'b'.repeat(63),'c'.repeat(63),'d'.repeat(61)].join('.')
  for (const value of [max+':65535','Tier_2:1','123','192.0.2.1:0000080','[::1]','[2001:db8::3]:8443'])
    assert.equal(fixed(value),'',value)
  for (const value of [null,42,undefined,'',' ',max+'d',max+':000080','-host','host-','host.','host..test',
    'host:0','host:-80','host:+80','host:65536','host:', 'host:１２', 'host:80:80', 'host\r\n', 'ü.test',
    '$host','*.example.org','http://origin','user@host','host?q','host#hash','host/path','[::1]x:80',
    '[::1]:','[::1]:-1','[127.0.0.1]','::1','[::1','[::gg]','[fe80::1%lo0]'])
    assert.match(fixed(value), /指定 Host/, String(value))
  for (const healthHost of ['123','host:0000080']) assert.match(check({healthHost}),/探活主机/)
})

test('switching protocols in the editor does not mutate the original or leak hidden fields', () => {
  const original = {
    ...service, healthHost:'status.example.org', attemptTimeoutMs:1500, maxInFlight:42, responseIdleMs:4000,
    endpoints:[{ ...a, drain:true }, { ...b, drain:false }],
  }
  const tcp = serviceDraft({ ...original, protocol:'tcp' }, '/ready', 'tcp')
  assert.equal(tcp.healthPath, 'tcp')
  assert.equal(tcp.attemptTimeoutMs, 1500)
  for (const key of ['healthHost', 'maxInFlight', 'responseIdleMs']) assert.ok(!(key in tcp))
  assert.equal(tcp.llm, false)
  assert.equal(tcp.serverName, '')
  assert.equal(tcp.preserveHost, false)
  const udp = serviceDraft({ ...original, protocol:'udp' }, '/ready', 'tcp')
  assert.equal(udp.healthPath, '')
  assert.equal(udp.retries, 0)
  assert.equal(udp.attemptTimeoutMs, 1500)
  const back = serviceDraft(original, '/ready', 'tcp')
  assert.deepEqual(back, { ...original, endpoints:[{ ...a, drain:true }, b] })
  assert.equal(original.endpoints[1].drain, false)
  assert.ok(!('healthHost' in serviceDraft(original, '', 'tcp')))
  assert.deepEqual(serviceDraft({ ...service, healthHost:'', attemptTimeoutMs:0 }, '/ready', ''), service)
})

test('draft weight preview keeps backups separate and excludes maintenance nodes', () => {
  const spare = { ...a, backup:true, host:'spare', weight:0 }
  assert.deepEqual(allocation([a,b,spare]), [
    { backup:false, entries:[{index:0,share:75}, {index:1,share:25}] },
    { backup:true, entries:[{index:2,share:100}] },
  ])
  assert.deepEqual(allocation([{...a,drain:true}, b]), [{backup:false, entries:[{index:1,share:100}]}])
  assert.deepEqual(allocation([{...a,drain:true}, {...spare,drain:true}]), [])
  assert.equal(check({endpoints:[{...a,drain:true}]}), '')
  assert.match(check({endpoints:[{...a,drain:'false'}]}), /维护/)
})

test('a published sample follows endpoint identity, not draft row order or a pending toggle', () => {
  const first = { service:'orders', endpoint:'a:8000', drain:false, healthy:true, inFlight:2 }
  const next = { ...first, endpoint:'[::1]:8080', drain:true, healthy:false, inFlight:0 }
  const published = { ...service, endpoints:[a,{ ...b, drain:true }] }
  const sample = { revision:7, at:'12:54:42', health:[first,next,{ ...first, service:'other', inFlight:88 }] }
  const draft = { ...service, endpoints:[b, { ...a, drain:true }, { ...a, port:8001 }] }
  assert.deepEqual(publishedHealth(sample, 7, published, draft, address), [next,first,undefined])
  assert.deepEqual(publishedHealth(sample, 8, published, draft, address), [])
  assert.deepEqual(publishedHealth(sample, 7, undefined, draft, address), [])
  assert.deepEqual(publishedHealth(sample, 7, published, { ...draft, protocol:'tcp' }, address), [])
  for (const partial of [{inFlight:undefined},{inFlight:-1},{healthy:undefined},{drain:undefined},{drain:true}]) {
    const faulty = { ...sample, health:[{ ...first, ...partial }] }
    assert.deepEqual(publishedHealth(faulty, 7, published, draft, address), [undefined,undefined,undefined])
  }
})
