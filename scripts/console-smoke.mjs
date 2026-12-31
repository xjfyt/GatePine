// Requires a built gateway with embedded UI. No user data, network services or browser profiles are reused.
import { chromium } from 'playwright-core'
import assert from 'node:assert/strict'
import { randomBytes } from 'node:crypto'
import { spawn } from 'node:child_process'
import { mkdir, mkdtemp, writeFile, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { createServer } from 'node:http'
import { once } from 'node:events'
import { setTimeout as sleep } from 'node:timers/promises'

const base = await mkdtemp(join(tmpdir(),'gatepine-e2e-'))
const listen = async server => {
  server.listen(0,'127.0.0.1')
  await once(server,'listening')
  return server.address().port
}
const port = async () => {
  const server = createServer()
  const p = await listen(server)
  await new Promise(done=>server.close(done))
  return p
}
const screenshots=process.env.GATEPINE_SCREENSHOTS
const up=createServer((req,res)=>{
  if(req.url==='/v1/chat'){
    res.writeHead(200,{'content-type':'application/json'})
    return res.end(JSON.stringify({usage:{prompt_tokens:110,completion_tokens:24}}))
  }
  if(req.url==='/v1/stream'){
    res.writeHead(200,{'content-type':'text/event-stream'})
    return res.end('data: {"usage":{"prompt_tokens":25,"completion_tokens":9}}\n\ndata: [DONE]\n\n')
  }
  res.end('received '+req.url)
})
let app, browser, page
const problems=[]
const capture=async name=>{
  if (!screenshots || await page.locator('textarea[aria-label=访问密钥]').count()) return
  await mkdir(screenshots,{recursive:true})
  await page.screenshot({path:join(screenshots,name+'.png'),animations:'disabled'})
}
try {
 const upstream=await listen(up)
 const admin=await port(), site=await port()
 await mkdir(join(base,'sites/portal'),{recursive:true})
 await writeFile(join(base,'sites/portal/index.html'),'GatePine portal')
 const endpoint='127.0.0.1:'+admin
 app=spawn(resolve(process.argv[2]||'target/debug/gatepine'),['--data-dir',base,'--admin',endpoint],{
   stdio:'inherit',env:{...process.env,GATEPINE_BOOTSTRAP_TOKEN:''}
 })
 const origin='http://'+endpoint
 for(let i=0;i<100;i++){
   if((await fetch(origin+'/healthz').catch(()=>null))?.ok)break
   if(app.exitCode!==null) throw Error('server startup failed')
   await sleep(70)
 }
 browser=await chromium.launch({executablePath:process.env.CHROMIUM_PATH||undefined})
 page=await browser.newPage({viewport:{width:1440,height:940},locale:'zh-CN'})
 page.setDefaultTimeout(8000)
 page.on('pageerror',err=>problems.push(err.message))
 page.on('response',r=>{if(r.status()>=400)problems.push(r.status()+' '+new URL(r.url()).pathname)})
 const btn=name=>page.getByRole('button',{name,exact:true})
 const navigate=async id=>{
   await page.locator('nav a[href="#'+id+'"]').click()
   // hashchange is asynchronous. Wait for the target screen before inspecting it.
   await page.locator('nav a[href="#'+id+'"][aria-current=page]').waitFor({state:'attached'})
   await page.locator('main h1').waitFor()
   await page.mouse.move(1,1)
 }
 const loaded = []
 page.on('request',r=>{ if (r.resourceType()==='script') loaded.push(new URL(r.url()).pathname) })
 const document = await page.goto(origin)
 assert.equal(document.headers()['cache-control'], 'no-store')
 await page.locator('input[name=username]').waitFor()
 assert.ok(!loaded.some(path=>/\/(Overview|AiGateway|Ops|Network)-/.test(path)), 'management pages were loaded at login')
 const entry = loaded.find(path=>path.startsWith('/assets/index-'))
 assert.ok(entry)
 for (const [path, cache] of [[entry, 'private, max-age=31536000, immutable'],
       ['/admin/v1/status', 'no-store'], ['/assets/missing-abcd1234.js', 'no-store'], ['/healthz','no-store']]) {
   const resource = await fetch(origin+path)
   assert.equal(resource.headers.get('cache-control'), cache, path)
   await resource.arrayBuffer()
 }
 await capture('setup')
 await page.locator('input[name=username]').fill('operator')
 await page.locator('input[name=password]').fill(randomBytes(24).toString('hex'))
 await page.locator('form button[type=submit]').click()
 await page.locator('nav').waitFor()
 await page.waitForLoadState('networkidle')
 const skip=page.getByRole('button',{name:'跳到主要内容'})
 assert.equal(await skip.evaluate(el=>getComputedStyle(el).pointerEvents),'none')
 await skip.focus()
 assert.equal(await skip.evaluate(el=>getComputedStyle(el).clipPath),'none')
 await page.keyboard.press('Enter')
 assert.equal(await page.locator('#gp-title:focus').count(),1)
 assert.equal(await skip.evaluate(el=>getComputedStyle(el).pointerEvents),'none')
 await capture('overview-empty')
 await btn('收起侧栏').click()
 await btn('展开侧栏').click()
 const interval=page.getByLabel('自动刷新间隔')
 await interval.selectOption('15')
 await page.reload()
 await page.locator('nav').waitFor()
 assert.equal(await interval.inputValue(),'15')
 await interval.selectOption('5')
 await btn('快速导航').click()
 await page.getByRole('combobox',{name:'查找页面'}).fill('llm')
 await page.getByRole('combobox',{name:'查找页面'}).press('Enter')
 await page.locator('nav a[href="#ai"][aria-current=page]').waitFor()
 await page.getByRole('heading',{name:'AI 网关',exact:true}).first().waitFor()
 await navigate('sites')
 await btn('新建站点').first().click()
 await page.getByRole('button',{name:/混合站点/}).click()
 await page.getByPlaceholder('app.example.com').fill('127.0.0.1')
 await page.getByLabel('端口',{exact:true}).fill(String(site))
 await page.getByPlaceholder('portal/dist').fill('portal')
 await page.getByPlaceholder('http://orders:8080').fill('http://127.0.0.1:'+upstream)
 await page.getByPlaceholder('用于新增路由和新服务').fill('研发环境 · 订单接口')
 await capture('wizard')
 await btn('保存到草案').click()
 await btn('预览发布').click()
 await page.getByText('预检通过',{exact:true}).waitFor()
 await page.getByLabel('发布说明').fill('回环混合站点验收')
 await capture('preview')
 const reply=page.waitForResponse(r=>r.url().endsWith('/publish'))
 await btn('确认发布').click()
 assert.equal((await reply).status(),200)
 const data='http://127.0.0.1:'+site
 assert.equal(await (await fetch(data+'/')).text(),'GatePine portal')
 assert.equal(await (await fetch(data+'/api/v1/orders?q=7')).text(),'received /v1/orders?q=7')
 assert.equal((await fetch(data+'/assets/missing.js')).status,404)
 for(let i=0;i<10;i++) await (await fetch(data+'/api/liveness')).text()
 await page.reload()
 await page.locator('nav').waitFor()
 for(const id of ['sites','services','routes','listeners','policies','certificates','users','keys','audit','releases','logs','overview']){
   await navigate(id)
   await page.waitForLoadState('networkidle')
   assert.ok(await page.locator('h1').count(),id)
   assert.ok(await page.evaluate(()=>document.documentElement.scrollWidth<=window.innerWidth),id+' overflow')
   if(screenshots){
     await page.locator('.gp-toast').waitFor({state:'hidden'})
     await page.evaluate(()=>window.scrollTo(0,0))
   }
   await capture(id)
   if(id==='users'){
     await btn('角色权限').click()
     await capture('roles')
   }
   if(id==='keys'){
     await btn('新建密钥').first().click()
     const dialog=page.locator('dialog[open]')
     await dialog.getByLabel('密钥名称').fill('local-monitor')
     assert.equal(await dialog.getByLabel('用途').inputValue(),'mcp')
     assert.equal(await dialog.getByLabel('有效天数').inputValue(),'30')
     assert.equal(await dialog.locator('input[type=checkbox]:checked').count(),1)
     await capture('new-key')
     // No screenshot, trace or assertions containing a secret while it is in the dialog.
     const reveal=async()=>{
       const key=await dialog.locator('textarea[aria-label=访问密钥]').inputValue()
       assert.ok(key.startsWith('gp_t_'))
       await dialog.locator('footer button').click()
       await dialog.waitFor({state:'hidden'})
       return key
     }
     const probe=async key=>(await fetch(origin+'/admin/v1/metrics',{headers:{Authorization:'Bearer '+key}})).status
     await btn('创建密钥').click()
     const initial=await reveal()
     assert.equal(await probe(initial),200)
     await page.reload()
     await page.getByText('local-monitor',{exact:true}).first().waitFor()
     await page.waitForLoadState('networkidle')
     await capture('keys-active')
     await btn('轮换').first().click()
     await btn('确认轮换').click()
     const renewed=await reveal()
     assert.equal(await probe(initial),401)
     assert.equal(await probe(renewed),200)
     await btn('撤销').first().click()
     await btn('确认撤销').click()
     await dialog.waitFor({state:'hidden'})
     assert.equal(await probe(renewed),401)
   }
 }
 await page.setViewportSize({width:390,height:844})
 await capture('mobile')
 for(const id of ['sites','routes','users','keys','overview']){
   await btn('打开导航').click()
   await navigate(id)
   await page.waitForLoadState('networkidle')
   assert.ok(await page.evaluate(()=>document.documentElement.scrollWidth<=window.innerWidth),id+' mobile overflow')
 }
 await page.setViewportSize({width:1440,height:940})
 const llm=page.getByRole('region',{name:'LLM 推理统计'})
 assert.equal(await llm.count(),0)
 await navigate('services')
 await page.getByRole('searchbox',{name:'搜索服务'}).fill('订单接口')
 await btn('研发环境 · 订单接口').waitFor()
 await btn('编辑').first().click()
 await page.getByLabel('标记为推理服务').check()
 await page.getByPlaceholder(/华东生产环境/).fill('研发环境 · 模型服务')
 await page.locator('details.acl summary').click()
 await page.getByLabel('白名单',{exact:true}).fill('127.0.0.0/8')
 await page.getByLabel('黑名单',{exact:true}).fill('192.0.2.1')
 await capture('service-options')
 await btn('保存到草案').click()
 await navigate('routes')
 await page.getByRole('searchbox',{name:'搜索路由'}).fill('模型服务')
 await page.locator('tbody tr').filter({hasText:'模型服务'}).first().waitFor()
 await btn('编辑').first().click()
 await page.getByPlaceholder(/记录用途/).fill('模型 API · 流式与普通调用')
 await btn('保存到草案').click()
 await btn('预览发布').click()
 await page.getByText('预检通过',{exact:true}).waitFor()
 await page.getByLabel('发布说明').fill('启用推理流量统计')
 const updated=page.waitForResponse(r=>r.url().endsWith('/publish'))
 await btn('确认发布').click()
 assert.equal((await updated).status(),200)
 await navigate('overview')
 await page.waitForLoadState('networkidle')
 assert.equal(await llm.count(),0)
 for(let i=0;i<8;i++){
   const response=await fetch(data+(i%2?'/api/v1/stream':'/api/v1/chat'))
   assert.equal(response.status,200)
   await response.text()
 }
 await page.reload()
 await llm.waitFor()
 await llm.getByText('672',{exact:true}).waitFor()
 await page.getByRole('group',{name:'排行维度'}).getByRole('button',{name:'接口'}).click()
 await page.getByText('模型 API · 流式与普通调用',{exact:true}).first().waitFor()
 if(screenshots){
   await page.evaluate(()=>window.scrollTo(0,0))
   await page.setViewportSize({width:1440,height:await page.evaluate(()=>document.documentElement.scrollHeight)})
   await capture('llm')
 }
 await page.setViewportSize({width:390,height:844})
 assert.ok(await page.evaluate(()=>document.documentElement.scrollWidth<=window.innerWidth),'mobile LLM overflow')
 await page.setViewportSize({width:1440,height:940})
 await page.evaluate(()=>sessionStorage.clear())
 await page.reload()
 await page.getByText('登录控制台',{exact:true}).waitFor()
 await capture('login')
 assert.deepEqual(problems,[])
 console.log('PASS  embedded console, setup, site wizard, preview, publish, HTTP, permissions, key creation/rotation/revocation, notes, IP lists, LLM metering, all sections, mobile layout')
} catch(err) {
 if(page)await capture('failure')
 console.error(problems)
 throw err
} finally {
 await browser?.close()
 if(app?.pid && app.exitCode===null){
   const stopped=once(app,'exit')
   app.kill('SIGINT')
   await stopped
 }
 up.close()
 await rm(base,{recursive:true,force:true})
}
