import test from 'node:test'
import assert from 'node:assert/strict'
import { project, remaining, siteReader } from './site.ts'

const stamp = minute => new Date(Date.UTC(2027,0,1,0,minute)).toISOString()
const key = 'gp_site_'+'0'.repeat(64)
const site = {
  host:'orders.example.test',port:443,protocol:'https',checkedAt:stamp(0),
  routes:{total:4,proxy:1,static:1,aggregate:1,redirect:1,exactPath:2,canary:1},
  certificate:{notBefore:stamp(-1),notAfter:stamp(60),validNow:true},
}
const ok = (value=site)=>({ok:true,json:async()=>({site:value,expiresAt:stamp(5)})})

test('both views project an explicit summary without merging private details',()=>{
  const incoming = {...site,listenerId:'web',note:'hidden',routes:{...site.routes,rows:['private']},
    certificate:{...site.certificate,san:['other.example.test']}}
  assert.deepEqual(project(incoming),site)
  for (const expected of [{...site,host:'other.example.test'},{...site,port:8443},{...site,protocol:'http'}])
    assert.throws(()=>project(incoming,expected))
  for (const patch of [
    {certificate:null},{protocol:'http'},{protocol:'udp'},{host:'*'},{host:'127.0.0.1'},
    {routes:{...site.routes,total:6}},{routes:{...site.routes,exactPath:5}},{checkedAt:'invalid'},
  ]) assert.throws(()=>project({...site,...patch}))
  const plain = {...site,protocol:'http',certificate:null}
  assert.deepEqual(project(plain),plain)
})

test('only a temporary credential can reach the single read endpoint',async t=>{
  const events=[],requests=[]
  const view = siteReader(state=>events.push(state),async (...args)=>{requests.push(args);return ok()})
  t.after(()=>view.clear())
  for (const input of ['', 'administrator', key+'1', key.slice(0,-1), key.toUpperCase()]) {
    await view.read(input)
    assert.equal(events.at(-1).phase,'input')
  }
  assert.equal(requests.length,0)
  await view.read(' '+key+'\n')
  assert.equal(requests.length,1)
  const [url,options] = requests[0]
  assert.equal(url,'/admin/v1/site-status')
  assert.equal(options.method,'GET')
  assert.equal(options.cache,'no-store')
  assert.equal(options.credentials,'omit')
  assert.equal(options.redirect,'error')
  assert.equal(options.referrerPolicy,'no-referrer')
  assert.ok(options.headers.Authorization==='Bearer '+key)
  assert.deepEqual(events.at(-1),{phase:'ready',site,expiresAt:stamp(5)})
  assert.ok(!JSON.stringify(events).includes(key))
})

test('refresh clears the previous summary immediately, all failures forget the credential',async t=>{
  for (const failed of [{ok:false,status:401},{ok:false,status:503},ok({}),null]) {
    const events=[]
    let calls=0
    const view=siteReader(state=>events.push(state),async()=>{
      if (++calls===1) return ok()
      if (!failed) throw new Error('network')
      return failed
    })
    t.after(()=>view.clear())
    await view.read(key)
    const refreshing=view.read()
    assert.deepEqual(events.at(-1),{phase:'pending'})
    await refreshing
    assert.equal(events.at(-1).phase,'input')
    await view.read()
    assert.equal(calls,2)
  }
})

test('late transport and body completions cannot restore a cleared or replaced summary',async t=>{
  const events=[]
  let calls=0, signal, deliver, parse
  const view=siteReader(state=>events.push(state),async (_url,opts)=>{
    if (++calls===1) {
      signal=opts.signal
      return new Promise(resolve=>{deliver=resolve})
    }
    if (calls===2) return {ok:true,json:()=>new Promise(resolve=>{parse=resolve})}
    return ok()
  })
  t.after(()=>view.clear())
  const old=view.read(key)
  view.clear()
  assert.ok(signal.aborted)
  deliver(ok())
  await old
  assert.deepEqual(events.at(-1),{phase:'input',message:''})
  const stale=view.read(key)
  await Promise.resolve()
  await view.read(key)
  parse({site:{...site,host:'old.example.test'},expiresAt:stamp(5)})
  await stale
  assert.equal(events.at(-1).site.host,site.host)
})

test('refresh cannot extend the original expiry, including while awaiting a reply',async t=>{
  let now=0, calls=0, state
  const view=siteReader(event=>{state=event},async()=>{
    if (++calls===3) now=310000
    return ok()
  },()=>now)
  t.after(()=>view.clear())
  await view.read(key)
  now=240000
  await view.read()
  assert.equal(state.phase,'ready')
  await view.read()
  assert.equal(state.phase,'input')
  assert.match(state.message,/已结束/)
  await view.read()
  assert.equal(calls,3)
  assert.equal(remaining(stamp(65),stamp(0)),3600000)
  assert.equal(remaining(stamp(-1),stamp(0)),0)
  assert.throws(()=>remaining('bad',stamp(0)))
})
