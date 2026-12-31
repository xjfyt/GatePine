import test from 'node:test'
import { readFileSync } from 'node:fs'
import assert from 'node:assert/strict'
import { renewalCommand, covers } from './RenewalCommand.ts'

const plan = {
  id:'portal', listener:'secure', names:['portal.example.com'], sni:'portal.example.com',
  port:8443, connect:'127.0.0.1', source:'pem', directory:'/srv/portal certs',
  email:'admin@example.com', agree:false, dnsPlugin:'dns-cloudflare', dnsFile:'/run/secrets/dns.ini',
  tokenFile:'/run/secrets/gatepine-token', adminPort:9080, caFile:'', days:30, hours:12,
}

test('PEM watch uses bounded checks, one existing listener and a credential path',()=>{
  const {command,error}=renewalCommand(plan)
  assert.equal(error,'')
  for(const part of ["--listener='secure'","--port='8443'","--token-file='/run/secrets/gatepine-token'",
    "--pem-dir='/srv/portal certs'", "--renew-before-days='30'", "--interval-hours='12'",'--watch --apply'])
    assert.ok(command.includes(part))
  assert.doesNotMatch(command,/agree-tos|create-port|allow-warnings|--email/)
})

test('Certbot requires explicit consent and preserves every certificate name',()=>{
  const params={...plan,source:'dns',names:['portal.example.com','*.example.com']}
  assert.equal(renewalCommand(params).command,'')
  assert.equal(renewalCommand({...params,source:'webroot',agree:true}).command,'')
  const {command}=renewalCommand({...params,agree:true})
  assert.match(command,/--domain='\*\.example\.com'/)
  assert.equal(command.match(/--domain=/g).length,2)
  assert.match(renewalCommand({...plan,source:'webroot',agree:true}).command,/--webroot=/)
})

const fixtures = JSON.parse(readFileSync(new URL('../../../../tests/fixtures/acme_cases.json',import.meta.url),'utf8'))
const custom = {
  ...plan, source:'webroot', agree:true, acmeDirectory:'https://acme.example.org:8443/directory',
  acmeConfigDir:'/var/lib/gatepine-renew/internal/config',
}

test('Certbot uses independent ACME and ingress trust, while PEM ignores dormant editor values',()=>{
  const internal={...custom,caFile:'/etc/gatepine/entry.pem',acmeCaFile:'/etc/Internal CA/issuer.pem'}
  for (const source of ['webroot','dns']) {
    const {command,error}=renewalCommand({...internal,source})
    assert.equal(error,'')
    for (const option of ["--acme-directory='https://acme.example.org:8443/directory'",
      "--acme-ca-file='/etc/Internal CA/issuer.pem'","--config-dir='/var/lib/gatepine-renew/internal/config'",
      "--ca-file='/etc/gatepine/entry.pem'"]) assert.ok(command.includes(option))
    assert.doesNotMatch(command,/--admin-ca|REQUESTS_CA_BUNDLE|--server=/)
    assert.equal(renewalCommand({...internal,source,agree:false}).command,'')
    assert.doesNotMatch(renewalCommand({...custom,source}).command,/--acme-ca-file|--ca-file/)
    const standard={...plan,source,agree:true}
    assert.deepEqual(renewalCommand({...standard,acmeDirectory:'',acmeCaFile:'',acmeConfigDir:''}),renewalCommand(standard))
    assert.doesNotMatch(renewalCommand(standard).command,/--acme-|--config-dir/)
  }
  const pem=renewalCommand({...internal,source:'pem',agree:false,acmeDirectory:'invalid'})
  assert.deepEqual(pem,renewalCommand({...plan,caFile:internal.caFile}))
})

test('custom signing requires a directory URL and a dedicated non-default Certbot configuration',()=>{
  for (const changes of [
    {acmeConfigDir:undefined},{acmeConfigDir:''},{acmeConfigDir:'/etc/letsencrypt'},
    {acmeDirectory:''},{acmeDirectory:undefined,acmeConfigDir:undefined,acmeCaFile:'/etc/ca.pem'},
  ]) {
    const result=renewalCommand({...custom,...changes})
    assert.equal(result.command,'')
    assert.match(result.error,/ACME 目录|Certbot 配置目录/)
  }
})

test('ACME command fields accept the same literal directory URLs and absolute paths as the CLI',()=>{
  for (const [field,valid,invalid,flag] of [
    ['acmeDirectory',fixtures.validDirectories,fixtures.invalidDirectories,'--acme-directory'],
    ['acmeCaFile',fixtures.validCaFiles,fixtures.invalidCaFiles,'--acme-ca-file'],
    ['acmeConfigDir',fixtures.validCaFiles,fixtures.invalidCaFiles,'--config-dir'],
  ]) {
    for (const value of valid) {
      const result=renewalCommand({...custom,[field]:value})
      assert.equal(result.error,'')
      assert.ok(result.command.includes(flag+"='"+value+"'"))
    }
    for (const value of invalid) {
      const result=renewalCommand({...custom,[field]:value})
      assert.equal(result.command,'')
      assert.equal(result.field,field)
      assert.ok(result.error && !result.error.includes(value))
    }
  }
})

test('SNI must match a concrete SAN or a single wildcard label',()=>{
  assert.equal(covers(['*.example.org'],'site.example.org'),true)
  assert.equal(covers(['*.example.org'],'deep.site.example.org'),false)
  assert.equal(covers(['*.example.org'],'*.example.org'),false)
  assert.equal(covers(['::1'],'::1'),true)
  assert.equal(covers(['127.0.0.1'],'127.0.0.2'),false)
})

test('invalid metadata and out-of-range parameters never produce partial commands',()=>{
  for(const changes of [{id:"bad'name"},{listener:'two words'},{tokenFile:'relative/file'},
    {directory:'/srv/../tmp'},{days:0},{days:91},{hours:1.5},{hours:25},{adminPort:0},
    {port:65536},{connect:'bad host'},{sni:'unrelated.example.com'},{source:'unknown'}]) {
    const result=renewalCommand({...plan,...changes})
    assert.ok(result.error)
    assert.equal(result.command,'')
  }
})

test('renewal reports are opt-in and require a separate absolute directory',()=>{
  assert.doesNotMatch(renewalCommand(plan).command,/--status-dir/)
  assert.doesNotMatch(renewalCommand({...plan,statusDir:''}).command,/--status-dir/)
  const withStatus=renewalCommand({...plan,statusDir:'/var/lib/renew job/status'})
  assert.match(withStatus.command,/--status-dir='\/var\/lib\/renew job\/status'/)
  assert.match(withStatus.command,/--watch --apply$/)
  for(const statusDir of ['../renew','/','//','/a/../b','/a/./b',"/folder'","/status\n"]) {
    const result=renewalCommand({...plan,statusDir})
    assert.ok(result.error)
    assert.equal(result.command,'')
  }
})
