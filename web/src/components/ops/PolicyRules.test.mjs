// Run from web/ with Node 24 using node --test src/components/ops/PolicyRules.test.mjs
import assert from 'node:assert/strict'
import test from 'node:test'
import { parseAddresses, corsDraft, corsFields, corsConflict, removesAiKey } from './PolicyRules.ts'

test('an authenticated AI route retains a keyed policy after edits or unbinding', () => {
  const next={id:'key',apiKeyEnv:'GATEPINE_KEY_CHAT'}
  const policies=new Map([['key',next],['secondary',next],['limits',{apiKeyEnv:''}]])
  const ai={action:'ai',policyIds:['key','limits']}
  assert.equal(removesAiKey(ai,policies,next,false),true)
  assert.equal(removesAiKey(ai,policies,{...next,apiKeyEnv:''},true),true)
  assert.equal(removesAiKey(ai,policies,next,true),false)
  assert.equal(removesAiKey({...ai,policyIds:['key','secondary']},policies,next,false),false)
  assert.equal(removesAiKey({...ai,action:'proxy'},policies,next,false),false)
  assert.equal(removesAiKey({...ai,policyIds:['limits']},policies,{id:'limits',apiKeyEnv:''},false),false)
})

const spa = 'https://app.example.org'
const dev = 'http://localhost:8080'
const admin = 'https://admin.example.org:8443'
const empty = { corsOrigin: '', corsOrigins: [], corsHeaders: [], corsCredentials: false, corsMaxAge: 0 }
const draft = { mode: 'specific', origins: spa, headers: '', credentials: false, maxAge: 0 }
// All validation failures must be actionable by the Chinese console.
const validation = { name: 'Error', message: /\p{Script=Han}/u }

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
