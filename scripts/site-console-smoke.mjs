// Exercise the embedded issuer and the separate read-only page with isolated
// browser contexts. Do not touch the system clipboard, record tokens or write traces.
import assert from 'node:assert/strict'
import { execFileSync, spawn } from 'node:child_process'
import { randomBytes } from 'node:crypto'
import { once } from 'node:events'
import { mkdir, mkdtemp, rm } from 'node:fs/promises'
import { createServer } from 'node:http'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { setTimeout as sleep } from 'node:timers/promises'
import { fileURLToPath } from 'node:url'
import { chromium } from 'playwright-core'

const host='127.0.0.1', desktop={width:1440,height:950}
const secret = ()=>randomBytes(24).toString('hex')
const owner = {username:'owner',password:secret(),bootstrapToken:secret()}
const viewer = {username:'reader',password:secret(),role:'viewer'}
const base = await mkdtemp(join(tmpdir(),'gatepine-site-ui-'))
const shots=process.env.GATEPINE_SCREENSHOTS
const env=Object.fromEntries(Object.entries(process.env).filter(([k])=>!k.startsWith('GATEPINE_')))
const errors=[], servers=[]
const deadline=()=>({signal:AbortSignal.timeout(15000)})
const close=server=>new Promise(done=>server.close(done))
const button=(page,name)=>page.getByRole('button',{name,exact:true})
let gateway,browser,session

async function reserve() {
  const server=createServer((_,res)=>{errors.push('unexpected origin request');res.writeHead(503).end()})
  servers.push(server)
  server.listen(0,host)
  await once(server,'listening',deadline())
  return server
}
async function capture(page,name,selector) {
  for (const width of [320,375,1440]) {
    await page.setViewportSize({width,height:width===1440?950:820})
    await page.locator(selector).first().waitFor()
    const safe=await page.evaluate(selector=>{
      const fields=document.querySelectorAll('input[type=password],textarea[aria-label="临时站点凭证"]')
      const elements=[document.documentElement,...document.querySelectorAll(selector)]
      return ![...fields].some(field=>!!field.value) &&
        elements.every(el=>el.scrollWidth<=el.clientWidth+1 && el.clientWidth<=innerWidth)
    },selector)
    assert.ok(safe,name+' has a filled credential field or overflows at '+width)
    if (shots) await page.screenshot({path:join(shots,'site-'+name+'-'+width+'.png'),animations:'disabled'})
  }
}

try {
  if (shots) await mkdir(shots,{recursive:true})
  await mkdir(join(base,'sites','private-site'),{recursive:true})
  const scripts=fileURLToPath(new URL('.',import.meta.url))
  const [domain,pem]=JSON.parse(execFileSync('python3',['-IB','-c',[
    'import json, sys','from pathlib import Path','sys.path.insert(0, sys.argv[1])',
    'from smoke import HOST, make_cert','print(json.dumps([HOST,make_cert(Path(sys.argv[2]),"openssl")[2]]))',
  ].join('\n'),scripts,base],{cwd:base,env,encoding:'utf8',timeout:60000}))
  const origin=await reserve(), control=await reserve(), web=await reserve(), tls=await reserve()
  const endpoint=host+':'+control.address().port, admin='http://'+endpoint, view=admin+'/site-view'
  await close(control)
  gateway=spawn(resolve(process.argv[2] || 'target/debug/gatepine'),['--data-dir',base,'--admin',endpoint],{
    cwd:base,stdio:'ignore',env:{...env,GATEPINE_BOOTSTRAP_TOKEN:owner.bootstrapToken,GATEPINE_KEY_SITE_TEST:secret()},
  })
  await once(gateway,'spawn',deadline())
  for (let i=0;;i++) {
    assert.ok(i<120 && gateway.exitCode===null && !gateway.signalCode,'gateway unavailable')
    if ((await fetch(admin+'/healthz',{signal:AbortSignal.timeout(1000)}).catch(()=>null))?.ok) break
    await sleep(75)
  }
  async function api(path,body,method=body?'POST':'GET') {
    const reply=await fetch(admin+'/admin/v1/'+path,{
      method,redirect:'error',...deadline(),body:body && JSON.stringify(body),
      headers:{'Content-Type':'application/json',...(session && {Authorization:'Bearer '+session})},
    })
    assert.equal(reply.status,200,path+' returned '+reply.status)
    return reply.json()
  }
  session=(await api('bootstrap',owner)).token
  await api('users/'+viewer.username,{role:viewer.role,password:viewer.password},'PUT')
  const cert=await api('certificates/import',pem)
  const service=(id,extra={})=>({id,protocol:'http',endpoints:[{host,port:origin.address().port}],...extra})
  const route=(id,extra={})=>({id,host:domain,listenerId:'tls-secret',pathPrefix:'/'+id,note:'private-note',...extra})
  const redirect=(id,site=domain)=>route(id,{host:site,listenerId:'web',action:'redirect',redirect:'/internal'})
  const sources=['catalog','stock'].map(name=>({name,serviceId:name,path:'/'+name,required:true}))
  const config={
    listeners:[{id:'web',bind:host,port:web.address().port,protocol:'http'},
      {id:'tls-secret',bind:host,port:tls.address().port,protocol:'https',certificateIds:[cert.id]}],
    certificates:[cert],policies:[{id:'access',apiKeyEnv:'GATEPINE_KEY_SITE_TEST'}],
    services:[service('backend'),service('trial'),...sources.map(s=>service(s.name,{aggregatePaths:[s.path]}))],
    routes:[
      route('orders',{action:'proxy',serviceId:'backend',exactPath:true,canaryServiceId:'trial',canaryPercent:10}),
      route('assets',{action:'static',mount:'private-site'}),
      route('docs',{action:'redirect',redirect:'/private-destination'}),
      route('summary',{action:'aggregate',exactPath:true,methods:['GET'],policyIds:['access'],aggregate:{timeoutMs:1000,sources}}),
      redirect('plain'),redirect('ip',host),redirect('all','*'),redirect('wild','*.example.test'),
      redirect('hidden','mixed.example.test'),
      route('models',{listenerId:'web',host:'mixed.example.test',action:'ai',policyIds:['access']}),
    ],
    aiTargets:[{id:'local',alias:'chat',provider:'openai',model:'demo',routeId:'models',serviceId:'backend'}],
  }
  await close(web)
  await close(tls)
  await api('publish',{baseRevision:0,config,reason:'精确站点与混合路由'})
  browser=await chromium.launch({executablePath:process.env.CHROMIUM_PATH || undefined})
  async function open() {
    const p=await browser.newPage({viewport:desktop,locale:'zh-CN'})
    p.setDefaultTimeout(12000)
    p.on('pageerror',e=>errors.push(e.name))
    p.on('dialog',d=>d.accept())
    await p.route('**/*',r=>{
      const url=new URL(r.request().url())
      if (url.origin!==admin || url.href.includes('gp_site_')) {
        errors.push('unexpected URL')
        return r.abort()
      }
      return r.continue()
    })
    return p
  }
  const page=await open()
  async function signIn(p,user) {
    await p.goto(admin)
    await p.locator('input[name=username]').fill(user.username)
    await p.locator('input[name=password]').evaluate((el,value)=>{
      el.value=value
      el.dispatchEvent(new Event('input',{bubbles:true}))
    },user.password)
    await p.locator('form button[type=submit]').click()
    await p.locator('nav').waitFor()
  }
  const readOnly=await open()
  await signIn(readOnly,viewer)
  assert.equal(await readOnly.locator('nav a[href="#keys"]').count(),0)
  await readOnly.close()
  await page.addInitScript(()=>{
    window.copies=[]
    Object.defineProperty(navigator,'clipboard',{value:{writeText:async text=>{
      window.copies.push(text===location.origin+'/site-view'?'address':/^gp_site_[a-f0-9]{64}$/.test(text)?'token':'unexpected')
    }}})
  })
  const dialog=page.locator('dialog[open]')
  const pick=dialog.getByLabel('站点范围')
  const summary=dialog.getByRole('article',{name:'可见的站点摘要'})
  const credential=dialog.getByLabel('临时站点凭证')
  const scope='tls-secret/'+domain
  await signIn(page,owner)
  await page.locator('nav a[href="#keys"]').click()
  await button(page,'新建密钥').waitFor()
  const draft=structuredClone(config)
  draft.routes.push(redirect('pending','draft.example.test'))
  await button(page,'配置文件').click()
  await dialog.getByLabel('配置 JSON').fill(JSON.stringify(draft))
  await button(dialog,'校验并替换草案').click()
  await dialog.waitFor({state:'hidden'})
  await button(page,'临时站点查看').click()
  await page.getByText('暂无有效授权',{exact:true}).waitFor()
  await capture(page,'empty','.introduction')
  await button(page,'复制查看地址').click()
  assert.deepEqual(await page.evaluate(()=>window.copies.splice(0)),['address'])

  async function preview() {
    await button(page,'新建临时授权').click()
    await pick.waitFor()
    const ids=await pick.locator('option').evaluateAll(nodes=>nodes.map(n=>n.value).filter(Boolean).sort())
    assert.deepEqual(ids,[scope,'web/'+domain].sort())
    assert.equal(await button(dialog,'签发临时凭证').count(),0)
    await pick.selectOption(scope)
    await button(dialog,'5 分钟').click()
    await button(dialog,'预览可见内容').click()
    await summary.waitFor()
    assert.ok((await summary.innerText()).includes('在有效期内'))
  }
  async function issue() {
    await button(dialog,'签发临时凭证').click()
    await credential.waitFor()
    assert.equal(await dialog.getByLabel('查看地址').inputValue(),view)
    const key=await credential.inputValue()
    assert.ok(/^gp_site_[a-f0-9]{64}$/.test(key))
    await button(dialog,'复制地址').click()
    await button(dialog,'复制凭证').click()
    assert.deepEqual(await page.evaluate(()=>window.copies.splice(0)),['address','token'])
    await dialog.locator('footer button').click()
    await dialog.waitFor({state:'hidden'})
    await page.locator('.grant').first().waitFor()
    assert.equal(await page.getByLabel('临时站点凭证').count(),0)
    return key
  }
  await preview()
  await capture(page,'preview','dialog[open],.op-fields,.site-summary')
  assert.deepEqual((await api('site-grants')).grants,[])
  await button(dialog,'返回修改').click()
  await pick.selectOption('web/'+domain)
  await button(dialog,'预览可见内容').click()
  await dialog.getByText('明文 HTTP').waitFor()
  await button(dialog,'取消').click()
  await preview()
  const first=await issue()
  await capture(page,'issued','.introduction,.grant')
  assert.equal((await api('site-grants')).grants.length,1)

  const fresh=await open()
  await fresh.goto(view)
  const freshInput=fresh.getByLabel('站点凭证',{exact:true})
  await freshInput.evaluate((el,value)=>{el.value=value},first)
  await button(fresh,'查看站点摘要').click()
  await fresh.getByRole('article').waitFor()
  await button(fresh,'清除').click()
  await freshInput.waitFor()
  assert.ok(await fresh.evaluate(()=>!localStorage.length && !sessionStorage.length))
  await fresh.close()

  const visitor=await open()
  const visits=[]
  visitor.on('request',request=>{
    const url=new URL(request.url())
    if (url.pathname.startsWith('/admin/')) visits.push(request.method()+' '+url.pathname+url.search)
  })
  await visitor.addInitScript(()=>{
    // This second, synthetic context represents an existing management tab.
    const local=localStorage, session=sessionStorage
    session.setItem('gatepine.session','preserve-me')
    window.storageTouches=0
    for (const [name,value] of [['localStorage',local],['sessionStorage',session]])
      Object.defineProperty(window,name,{configurable:true,get(){window.storageTouches++;return value}})
    window.untouched=()=>window.storageTouches===0 && local.length===0 &&
      session.length===1 && session.getItem('gatepine.session')==='preserve-me'
  })
  await visitor.clock.install()
  await visitor.goto(view+'?unused=1#discard')
  const input=visitor.getByLabel('站点凭证',{exact:true})
  const card=visitor.getByRole('article',{name:'可见的站点摘要'})
  const read=async key=>{
    // Avoid printing the generated input as an argument to a timed-out locator.
    await input.evaluate((el,value)=>{el.value=value;el.dispatchEvent(new Event('input',{bubbles:true}))},key)
    await button(visitor,'查看站点摘要').click()
    await card.waitFor()
  }
  await input.waitFor()
  assert.equal(visitor.url(),view)
  await capture(visitor,'visitor','.panel')
  assert.deepEqual(visits,[])
  await read(first)
  const shown=await card.innerText()
  for (const text of [domain,'HTTPS','共 4 条','精确路径 2 条','灰度分流 1 条','在有效期内']) assert.ok(shown.includes(text))
  for (const text of ['private','backend','mixed.example.test','tls-secret','/orders',cert.id]) assert.ok(!shown.includes(text))
  await capture(visitor,'summary','.panel,.site-summary')
  await visitor.clock.fastForward(301000)
  await visitor.getByRole('alert').waitFor()
  assert.equal(await card.count(),0)
  await read(first)
  const held=Promise.withResolvers(), resume=Promise.withResolvers()
  await visitor.route('**/admin/v1/site-status',async r=>{
    const response=await r.fetch()
    held.resolve()
    await resume.promise
    await r.fulfill({response}).catch(()=>{})
  },{times:1})
  await button(visitor,'刷新摘要').click()
  const timeout=setTimeout(()=>held.reject(new Error('refresh response was not observed')),15000)
  try {
    await held.promise
    assert.equal(await card.count(),0)
    await button(visitor,'取消查看').click()
  } finally { clearTimeout(timeout);resume.resolve() }
  await input.waitFor()
  await read(first)
  await visitor.evaluate(()=>window.dispatchEvent(new Event('pagehide')))
  await input.waitFor()
  assert.ok(!(await input.inputValue()))
  await read(first)
  await visitor.evaluate(()=>{
    Object.defineProperty(document,'hidden',{value:true,configurable:true})
    document.dispatchEvent(new Event('visibilitychange'))
    delete document.hidden
  })
  await input.waitFor()
  assert.equal(await card.count(),0)
  await read(first)
  await button(page,'撤销').click()
  await button(dialog,'确认撤销').click()
  await page.getByText('暂无有效授权',{exact:true}).waitFor()
  await button(visitor,'刷新摘要').click()
  await visitor.getByRole('alert').waitFor()
  assert.equal(await card.count(),0)
  assert.ok(await visitor.evaluate(()=>window.untouched()))

  await preview()
  config.routes[0].note='revised-private-note'
  await api('publish',{baseRevision:1,config,reason:'使先前的预览过期'})
  await button(dialog,'签发临时凭证').click()
  await dialog.waitFor({state:'hidden'})
  await page.getByText('已发布 v2',{exact:true}).waitFor()
  assert.deepEqual((await api('site-grants')).grants,[])
  await preview()
  const second=await issue()
  await read(second)
  await button(page,'退出登录').click()
  await page.locator('input[name=username]').waitFor()
  await button(visitor,'刷新摘要').click()
  await visitor.getByRole('alert').waitFor()
  assert.ok(await visitor.evaluate(()=>window.untouched()))
  assert.ok(visits.length>=6 && visits.every(path=>path==='GET /admin/v1/site-status'))
  assert.deepEqual(errors,[])
  console.log('PASS  UI site grants, published scope, TLS summary, one-time copy, cancellation, expiry, revoke and logout')
} finally {
  await browser?.close()
  if (gateway?.pid && gateway.exitCode===null && !gateway.signalCode) {
    const stopped=once(gateway,'exit')
    gateway.kill('SIGINT')
    await stopped
  }
  for (const server of servers) if (server.listening) await close(server)
  await rm(base,{recursive:true,force:true})
}
