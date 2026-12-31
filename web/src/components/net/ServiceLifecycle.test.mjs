import assert from 'node:assert/strict'
import test from 'node:test'
import { address, checkService } from './resources.ts'
import { allocation, publishedHealth, serviceDraft } from './ServiceLifecycle.ts'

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
