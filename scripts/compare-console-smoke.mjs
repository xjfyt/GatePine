// Use a temporary gateway with an isolated browser profile. No traffic should
// reach the bound HTTP origin when evaluating saved examples or previewing.
import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { randomBytes } from 'node:crypto'
import { once } from 'node:events'
import { mkdtemp, readFile, rm } from 'node:fs/promises'
import { createServer } from 'node:http'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { setTimeout as sleep } from 'node:timers/promises'
import { chromium } from 'playwright-core'

const host = '127.0.0.1'
const base = await mkdtemp(join(tmpdir(), 'gatepine-compare-ui-'))
const secret = () => randomBytes(24).toString('hex')
const owner = { username:'owner', password:secret(), bootstrapToken:secret() }
const operator = { username:'editor', password:secret(), role:'operator' }
const viewer = { username:'reader', password:secret(), role:'viewer' }
const compare = '**/admin/v1/simulate/compare'
const desktop = { width:1440, height:950 }
const servers = []
let gateway, browser, hits = 0
async function reserve(handler) {
  const server = createServer(handler)
  servers.push(server)
  server.listen(0,host)
  await once(server,'listening')
  return server
}
const close = server => new Promise(done => server.close(done))
const call = (url,options) => fetch(url,{ redirect:'error',signal:AbortSignal.timeout(10000),...options })

try {
  const origin = await reserve((_,res)=>{ hits++; res.writeHead(200).end() })
  const site = await reserve(), control = await reserve()
  const endpoint = host + ':' + control.address().port
  const admin = 'http://' + endpoint
  const config = {
    listeners:[{ id:'web', protocol:'http', bind:host, port:site.address().port }],
    routes:[{ id:'orders', listenerId:'web', host:'portal.example.org', pathPrefix:'/api', stripPrefix:true,
      serviceId:'origin', action:'proxy', policyIds:['branch'] }],
    services:[{ id:'origin', protocol:'http', endpoints:[{host,port:origin.address().port}] }],
    policies:[{ id:'branch', allowIps:['192.0.2.0/24'] }], certificates:[],
  }
  const env = Object.fromEntries(Object.entries(process.env).filter(([key])=>!key.startsWith('GATEPINE_')))
  await close(control)
  gateway = spawn(resolve(process.argv[2] || 'target/debug/gatepine'),['--data-dir',base,'--admin',endpoint],{
    cwd:base, env:{...env,GATEPINE_BOOTSTRAP_TOKEN:owner.bootstrapToken}, stdio:'inherit',
  })
  await once(gateway,'spawn')
  for (let i=0; ; i++) {
    if (gateway.exitCode!==null || gateway.signalCode) throw Error('gateway exited during startup')
    if ((await call(admin+'/healthz').catch(()=>null))?.ok) break
    assert.ok(i<120,'gateway did not become ready')
    await sleep(75)
  }
  let token
  async function api(path,body,method = body ? 'POST' : 'GET') {
    const reply = await call(admin+'/admin/v1/'+path,{
      method, headers:{ 'Content-Type':'application/json', ...(token && {Authorization:'Bearer '+token}) },
      body:body && JSON.stringify(body),
    })
    assert.equal(reply.status,200,path+' returned '+reply.status)
    return reply.json()
  }
  token = (await api('bootstrap',owner)).token
  for (const {username,role,password} of [operator,viewer]) await api('users/'+username,{role,password},'PUT')
  await close(site)
  assert.equal((await api('publish',{baseRevision:0,config,reason:'样例基线'})).revision,1)

  browser = await chromium.launch({executablePath:process.env.CHROMIUM_PATH || undefined})
  const page = await browser.newPage({ viewport:desktop, locale:'zh-CN' })
  page.setDefaultTimeout(15000)
  const errors = [], calls = []
  page.on('pageerror',err=>errors.push(err.name))
  page.on('dialog',event=>event.accept())
  page.on('request',r=>{
    if (r.url().endsWith('/simulate/compare')) calls.push(r.postDataJSON())
    if (r.url().endsWith('/publish')) errors.push('unexpected publish')
  })
  const dialog = page.locator('dialog[open]')
  const panel = dialog.locator('.samples')
  const button = (name,scope=page)=>scope.getByRole('button',{name,exact:true})
  const field = name=>dialog.getByLabel(name,{exact:true})
  const login = async user=>{
    await page.locator('input[name=username]').fill(user.username)
    await page.locator('input[name=password]').fill(user.password)
    await page.locator('form button[type=submit]').click()
    await page.locator('nav a[href="#routes"]').click()
    await button('路由试算').waitFor()
  }
  const dismiss = async ()=>{
    await page.keyboard.press('Escape')
    await dialog.waitFor({state:'hidden'})
  }
  async function narrow() {
    await page.setViewportSize({width:375,height:812})
    for (const view of [dialog,panel]) {
      assert.ok(await view.evaluate(el=>el.scrollWidth<=el.clientWidth+1 && el.clientWidth<=innerWidth),
        'dialog and sample panel must fit mobile viewport')
    }
    await page.setViewportSize(desktop)
  }
  async function upload(data) {
    await panel.locator('input[type=file]').setInputFiles({
      name:'samples.json', mimeType:'application/json', buffer:Buffer.from(JSON.stringify(data)),
    })
  }
  async function preview(prefix) {
    const draft = structuredClone(config)
    Object.assign(draft.routes[0],{stripPrefix:false,rewritePrefix:prefix})
    draft.policies[0].allowIps = ['198.51.100.0/24']
    await button('配置文件').click()
    await dialog.getByLabel('配置 JSON').fill(JSON.stringify(draft))
    await button('校验并替换草案',dialog).click()
    await dialog.waitFor({state:'hidden'})
    await button('预览发布').click()
    await dialog.getByText('预检通过',{exact:true}).waitFor()
    await field('发布说明').fill('调整前缀和来源')
    assert.equal(await panel.locator('.summary').count(),0,'an edited proposal needs a fresh comparison')
  }
  async function run(status=200) {
    const response = page.waitForResponse(compare)
    await button('对照全部',panel).click()
    const result = await response
    assert.equal(result.status(),status)
    if (status===200) await panel.locator('.summary').waitFor()
    return result.json()
  }

  await page.goto(admin)
  await login(operator)
  await button('路由试算').click()
  await field('路径').fill('/api/synthetic-check?page=2')
  await field('直接连接 IP（选填）').fill('192.0.2.10')
  await field('请求头 · 每行一项').fill('X-Region: cn')
  await button('开始试算',dialog).click()
  await dialog.locator('.sim-result').getByText('静态检查通过').waitFor()
  await button('加入样例',dialog).click()
  await field('直接连接 IP（选填）').fill('198.51.100.10')
  await button('加入样例',dialog).click()
  await field('请求域名').fill('other.example.org')
  await button('加入样例',dialog).click()
  const filter = panel.getByLabel('筛选样例站点')
  await filter.selectOption('web · portal.example.org')
  assert.equal(await panel.locator('.row').count(),2)
  await button('填入',panel).first().click()
  assert.equal(await field('直接连接 IP（选填）').inputValue(),'192.0.2.10')
  assert.equal(await field('查询参数 · 每行一项').inputValue(),'page=2')
  await filter.selectOption('')
  assert.equal(await panel.locator('.row').count(),3)
  const pending = page.waitForEvent('download')
  await button('导出全部',panel).click()
  const download = await pending
  const saved = JSON.parse(await readFile(await download.path(),'utf8'))
  await download.delete()
  assert.deepEqual(Object.keys(saved),['version','samples'])
  assert.equal(saved.samples.length,3)
  assert.deepEqual(saved.samples[0].query,{page:'2'})
  const unexpected = { ...saved.samples[0], headers:{Authorization:'synthetic-value'} }
  await upload({version:1,samples:[{...saved.samples[0],path:'/other'},unexpected]})
  await panel.getByRole('alert').waitFor()
  assert.equal(await panel.locator('.row').count(),3,'invalid file must not partially merge')
  assert.equal(calls.length,0,'import must stay local')
  const initial = await run()
  assert.deepEqual(initial.results.map(pair=>pair.changed),[false,false,false])
  assert.deepEqual(initial.results.map(pair=>pair.before.branches[0].outcome),['pass','deny','noMatch'])
  await button('移除第 3 条样例',panel).click()
  assert.equal(await panel.locator('.summary').count(),0)
  await upload(saved)
  await panel.locator('.row').nth(2).waitFor()
  assert.equal(calls.length,1)
  await narrow()
  assert.equal(await page.evaluate(()=>[localStorage,sessionStorage].some(storage=>
    Object.values(storage).some(value=>value.includes('synthetic-check')))),false)
  await dismiss()

  await preview('/v2')
  // A real comparison remains in flight. Disable submission until the result
  // has been checked against this proposal and exact sequence of samples.
  let release
  const hold = new Promise(done=>{release=done})
  await page.route(compare,async route=>{await hold; await route.continue()},{times:1})
  const started = page.waitForRequest(compare)
  const pendingResult = run()
  try {
    await started
    assert.ok(await button('确认发布',dialog).isDisabled())
  } finally { release() }
  const {results} = await pendingResult
  assert.deepEqual(results.map(pair=>pair.changed),[true,true,false])
  assert.equal(calls.at(-1).baseRevision,1)
  assert.equal(calls.at(-1).samples.length,3)
  assert.match(await panel.locator('.pair').innerText(),/403/)
  assert.match(await panel.locator('.pair').innerText(),/\/v2\/synthetic-check/)
  assert.ok(await button('确认发布',dialog).isEnabled())
  await narrow()
  const onlyChanges = button('只看变化',panel)
  await onlyChanges.click()
  assert.equal(await panel.locator('.row').count(),2)
  await filter.selectOption('web · other.example.org')
  await panel.getByText('所选站点的样例均无变化。').waitFor()
  await onlyChanges.click()
  assert.equal(await panel.locator('.row').count(),1)
  await dismiss()

  await preview('/v3')
  assert.equal((await run()).results[0].after.path,'/v3/synthetic-check')
  assert.equal((await api('publish',{baseRevision:1,config,reason:'另一位管理员发布'})).revision,2)
  await run(409)
  await dialog.getByRole('alert').waitFor()
  assert.ok(await button('确认发布',dialog).isDisabled())
  assert.equal(await panel.locator('.summary').count(),0)
  await dismiss()
  await button('退出登录').click()

  await login(viewer)
  assert.equal(await button('预览发布').count(),0)
  await button('路由试算').click()
  await panel.getByText('0 / 32',{exact:true}).waitFor()
  await panel.locator('.toggle').click()
  await upload(saved)
  await panel.locator('.row').nth(2).waitFor()
  assert.equal((await run()).baseRevision,2)
  await page.route(compare,route=>route.fulfill({status:401,json:{error:'会话过期'}}),{times:1})
  await run(401)
  await login(viewer)
  await button('路由试算').click()
  await panel.getByText('0 / 32',{exact:true}).waitFor()
  assert.equal(hits,0)
  assert.equal((await api('metrics')).requests,0)
  assert.equal((await api('config')).revision,2)
  assert.deepEqual(errors,[])
  console.log('PASS  UI sample import, source and path comparison, re-edit, conflict, read-only access, expiry and mobile layout')
} finally {
  await browser?.close()
  if (gateway?.pid && gateway.exitCode===null && !gateway.signalCode) {
    const stopped = once(gateway,'exit')
    gateway.kill('SIGINT')
    await stopped
  }
  for (const server of servers) if (server.listening) await close(server)
  await rm(base,{recursive:true,force:true})
}
