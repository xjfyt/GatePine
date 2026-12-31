import test from 'node:test'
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
