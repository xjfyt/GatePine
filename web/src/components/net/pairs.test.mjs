import test from 'node:test'
import assert from 'node:assert/strict'
import { checkPrefix, exampleRewrite, readPairs, redirectIssue, writePairs } from './pairs.ts'

test('field parsing preserves separators in values and prevents ambiguous names', () => {
  const headers = {'x-region':'cn:1'}
  assert.deepEqual(readPairs(writePairs(headers), 'header'), headers)
  assert.throws(() => readPairs('X-Mode: a\nx-mode: b', 'header'), /重复/)
  assert.deepEqual(readPairs('version=1=2\nVersion=3', 'query'), {version:'1=2',Version:'3'})
  assert.throws(() => readPairs('bad', 'query'), /分隔符/)
})

test('match and replacement prefixes use canonical paths', () => {
  for (const path of ['/', '/api/v2', '/%E6%9D%BE', '/org%20name']) assert.equal(checkPrefix(path), '')
  for (const path of ['', 'v2', '/v2/', '//v2', '/./v2', '/../', '/a?x=0', '/a#1', '/a b', '/中文',
    '/%2F', '/%61', '/%00', '/%23%2e', '/%252e', '/%E6', '/%ZZ', '/%e6%9d%be', '/'+'x'.repeat(16384)]) {
    assert.ok(checkPrefix(path), path)
  }
})

test('rewrite examples retain query and avoid duplicate slashes at the root', () => {
  assert.equal(exampleRewrite('/api', 'keep', '/v2'), '/api/orders?page=2 → /api/orders?page=2')
  assert.equal(exampleRewrite('/api', 'strip', '/v2'), '/api/orders?page=2 → /orders?page=2')
  assert.equal(exampleRewrite('/', 'replace', '/v2'), '/orders?page=2 → /v2/orders?page=2')
  assert.equal(exampleRewrite('/v1', 'replace', '/'), '/v1/orders?page=2 → /orders?page=2')
})

test('exact match preview never appends an unmatched child segment', () => {
  assert.equal(exampleRewrite('/api', 'keep', '', true), '/api?page=2 → /api?page=2')
  assert.equal(exampleRewrite('/api', 'strip', '', true), '/api?page=2 → /?page=2')
  assert.equal(exampleRewrite('/', 'replace', '/v2', true), '/?page=2 → /v2?page=2')
})

test('redirect code set and relative vs absolute destination rules', () => {
  for (const code of [0,301,302,303,307,308]) {
    assert.equal(redirectIssue('/new/?lang=zh#top', code), '')
    assert.equal(redirectIssue('https://example.org/docs', code), '')
  }
  assert.ok(redirectIssue('/new', 304))
  for (const value of ['//example.org', 'ftp://example.org', 'https://name@example.org',
    'http://bad:port', '/a/../b', '/a/%2e%2e', '/hello world', 'docs']) assert.ok(redirectIssue(value, 307))
})

test('query forwarding requires an unambiguous same-site path and preserves fixed redirects', () => {
  for (const code of [0,301,302,303,307,308]) {
    for (const value of ['/', '/api/', '/a%3Fb%23c', '/%E6%9D%BE/', '/' + 'a'.repeat(8191)])
      assert.equal(redirectIssue(value, code, true), '', value)
    for (const value of ['https://example.org/docs', 'http://example.org', '/x?', '/x#', '/x?lang=zh#here']) {
      assert.equal(redirectIssue(value, code, false), '')
      assert.match(redirectIssue(value, code, true), /取消勾选/)
    }
  }
  for (const value of ['', '//example.org', '///', 'docs/', '/a//b', '/a/..', '/a/%2e%2e',
    '/a\\b', '/x%2F', '/x%5c', '/x%25', '/x%0a', '/x%zz', '/x%FF', '/' + 'a'.repeat(8192)])
    assert.ok(redirectIssue(value, 307, true), value)
  assert.match(redirectIssue('/api/', 304, true), /状态码/)
})
