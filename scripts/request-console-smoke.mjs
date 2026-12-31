// Run only against a disposable instance and an isolated loopback origin.
import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { randomBytes } from 'node:crypto'
import { once } from 'node:events'
import { mkdir, mkdtemp, readFile, rm } from 'node:fs/promises'
import { createServer, get } from 'node:http'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { setTimeout as sleep } from 'node:timers/promises'
import { chromium } from 'playwright-core'

const host = '127.0.0.1', domain = 'orders.example.org', legacy = 'archive.example.org'
const base = await mkdtemp(join(tmpdir(),'gp-request-'))
const desktop = {width:1440,height:920}
const secret = () => randomBytes(24).toString('hex')
const owner = {username:'admin',password:secret()}, viewer = {username:'observer',password:secret()}
const deadline = () => ({signal:AbortSignal.timeout(10000)})
const consumer = secret(), errors = [], servers = []
let gateway, browser, pending
async function open(server) {
  servers.push(server)
  server.listen(0,host)
  await once(server,'listening',deadline())
  return server.address().port
}
const close = server => new Promise(done => server.close(done))
try {
  const origin = await open(createServer((req,res)=>{
    req.resume()
    if (req.url === '/v1/chat/completions') {
      res.writeHead(200,{'Content-Type':'text/event-stream'})
      res.write('data: {"choices":[{"delta":{"content":"hello"}}]}\n\n')
      pending = res
    } else res.writeHead(503).end('maintenance')
  }))
  const reserved = createServer(), placeholder = createServer()
  const port = await open(reserved), admin = host+':'+await open(placeholder)
  const url = 'http://'+admin
  await close(placeholder)
  const env = Object.fromEntries(Object.entries(process.env).filter(([key])=>!key.startsWith('GATEPINE_')))
  gateway = spawn(resolve(process.argv[2] || 'target/debug/gatepine'),['--data-dir',base,'--admin',admin],{
    cwd:base,stdio:'inherit',env:{...env,GATEPINE_KEY_DEMO:consumer},
  })
  await once(gateway,'spawn')
  for (let i=0; ; i++) {
    if (gateway.exitCode !== null || gateway.signalCode) throw Error('gateway exited before becoming ready')
    if ((await fetch(url+'/healthz',deadline()).catch(()=>null))?.ok) break
    assert.ok(i<150,'gateway did not become ready')
    await sleep(80)
  }
  let token
  async function api(path,body,method=body ? 'POST' : 'GET') {
    const response = await fetch(url+'/admin/v1/'+path,{
      method,redirect:'error',...deadline(),
      headers:{'Content-Type':'application/json',...(token && {Authorization:'Bearer '+token})},
      body:body && JSON.stringify(body),
    })
    assert.equal(response.status,200,path+' returned '+response.status)
    return response.json()
  }
  token = (await api('bootstrap',owner)).token
  await api('users/'+viewer.username,{password:viewer.password,role:'viewer'},'PUT')
  const config = JSON.parse(await readFile(new URL('../examples/ai-loopback.json',import.meta.url)))
  config.listeners[0].port = port
  config.services[0].endpoints[0].port = origin
  config.services[0].note = '订单结算'
  config.routes[0].requestId = true
  const route = {action:'proxy',pathPrefix:'/',listenerId:config.listeners[0].id,serviceId:config.services[0].id}
  config.routes.push({...route,id:'orders',host:domain,note:'订单查询',requestId:true},
    {...route,id:'archive',host:legacy,note:'历史账单'})
  await close(reserved)
  assert.equal((await api('publish',{baseRevision:0,config,reason:'定位访问记录'})).revision,1)
  async function probe(authority) {
    const response = await new Promise((accept,reject) => {
      get({host,port,path:'/',headers:{Host:authority},...deadline()},accept).on('error',reject)
    })
    assert.equal(response.statusCode,503)
    response.resume()
    await once(response,'end',deadline())
    return response.headers['x-request-id']
  }
  const incident = await probe(domain)
  assert.ok(incident)
  assert.equal(await probe(legacy),undefined)
  browser = await chromium.launch({executablePath:process.env.CHROMIUM_PATH || undefined})
  const page = await browser.newPage({viewport:desktop,locale:'zh-CN'})
  page.setDefaultTimeout(12000)
  page.on('pageerror',err=>errors.push(err.name))
  // Exercise the same fallback as an intranet browser without clipboard access.
  await page.addInitScript(()=>Object.defineProperty(navigator,'clipboard',{value:undefined}))
  const button = (name,scope=page)=>scope.getByRole('button',{name,exact:true})
  const region = name=>page.getByRole('region',{name,exact:true})
  const dialog = page.getByRole('dialog',{name:'请求诊断'})
  const focus = region('请求定位'), logs = region('访问记录')
  const rows = logs.locator('tbody tr')
  const navigate = name=>page.locator('nav a[href="#'+name+'"]').click()
  async function login(user) {
    await page.locator('input[name=username]').fill(user.username)
    await page.locator('input[name=password]').fill(user.password)
    await page.locator('form button[type=submit]').click()
  }
  async function layouts(scope,name) {
    for (const [label,viewport] of [['desktop',desktop],['mobile',{width:375,height:810}],['compact',{width:320,height:730}]]) {
      await page.setViewportSize(viewport)
      await scope.scrollIntoViewIfNeeded()
      assert.ok(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth+1),name+' page overflow on '+label)
      assert.ok(await scope.evaluate(el=>el.scrollWidth<=el.clientWidth+1),name+' overflow on '+label)
      if (process.env.GATEPINE_SCREENSHOTS) {
        await mkdir(process.env.GATEPINE_SCREENSHOTS,{recursive:true})
        await page.screenshot({path:join(process.env.GATEPINE_SCREENSHOTS,'request-'+name+'-'+label+'.png'),animations:'disabled'})
      }
    }
    await page.setViewportSize(desktop)
  }
  async function noStoredRequest(id) {
    assert.equal(new URL(page.url()).hash,'#logs')
    assert.ok(!page.url().includes(id))
    assert.equal(await page.evaluate(id=>JSON.stringify([sessionStorage,localStorage,history.state]).includes(id),id),false)
  }
  await page.goto(url+'/#sites')
  await login(viewer)
  await button(domain).click()
  await button('诊断请求',region('线上采样')).click()
  await dialog.getByText(incident,{exact:true}).waitFor()
  await noStoredRequest(incident)
  for (const note of ['订单查询','订单结算']) await dialog.getByText(note,{exact:true}).waitFor()
  await layouts(dialog,'detail')
  await page.keyboard.press('Escape')
  await dialog.waitFor({state:'hidden'})
  assert.equal(await rows.count(),1)
  await button('复制请求 ID',focus).click()
  assert.equal(await logs.getByLabel('请手动复制请求 ID').inputValue(),incident)
  await button('清除筛选',logs).click()
  assert.equal(await rows.count(),2)
  await page.setViewportSize({width:320,height:730})
  const more = logs.getByRole('button',{name:/更多筛选/})
  const services = logs.getByLabel('按命中服务筛选')
  assert.equal(await services.isVisible(),false)
  await button('仅错误',logs).click()
  await more.click()
  await services.selectOption('demo-origin')
  await more.click()
  await button('移除 服务 demo-origin',logs).click()
  assert.equal(await services.inputValue(),'')
  await logs.getByLabel('搜索访问日志').fill('订单查询')
  assert.equal(await rows.count(),1)
  await rows.getByText('订单结算',{exact:true}).waitFor()
  await layouts(logs,'filters')
  await navigate('sites')
  await button(legacy).click()
  await button('查看同路由记录',region('线上采样')).click()
  await logs.getByText(/未记录请求 ID，已按版本和路由筛选/).waitFor()
  assert.equal(await dialog.count(),0)
  assert.equal(await rows.count(),1)
  await rows.getByText('历史账单',{exact:true}).waitFor()
  await navigate('overview')
  await navigate('logs')
  await rows.nth(1).waitFor()
  assert.equal(await focus.count(),0)

  // The routing decision exists before the long stream's final log entry.
  const stream = await fetch('http://'+host+':'+port+'/ai/v1/chat/completions',{
    method:'POST',headers:{'Content-Type':'application/json',Authorization:'Bearer '+consumer},
    body:JSON.stringify({model:'chat',stream:true,messages:[{role:'user',content:'hello'}]}),
    signal:AbortSignal.timeout(60000),
  })
  assert.equal(stream.status,200)
  const id = stream.headers.get('x-request-id')
  assert.ok(id)
  async function openDecision() {
    await navigate('ai')
    // Read a fresh pair of log and decision windows. Their retention differs.
    await page.reload()
    await page.locator('summary').filter({hasText:'最近调度'}).click()
    await page.getByLabel('按请求 ID 筛选调度').fill(id)
    await button('诊断请求').click()
  }
  await openDecision()
  await focus.getByText(/暂未找到/).waitFor()
  await noStoredRequest(id)
  assert.equal(await rows.count(),0)
  await layouts(focus,'pending')
  pending.end('data: {"choices":[{"delta":{"content":"ok"},"finish_reason":"stop"}]}\n\ndata: [DONE]\n\n')
  assert.match(await stream.text(),/\[DONE\]/)
  await focus.getByRole('button',{name:/重试定位|诊断请求/}).click()
  await dialog.getByText('模型调度',{exact:true}).waitFor()
  await dialog.getByText(id,{exact:true}).waitFor()
  await button('筛选同类记录',dialog).click()
  await focus.waitFor({state:'hidden'})
  assert.equal(await rows.count(),1)
  for (let count=0;count<100;count++) await probe(legacy)
  await openDecision()
  await focus.getByText(/暂未找到/).waitFor()
  await button('重试定位',focus).click()
  await focus.getByText(/暂未找到/).waitFor()
  assert.equal(await dialog.count(),0)
  await button('退出登录').click()
  await login(owner)
  await rows.first().waitFor()
  assert.equal(await rows.count(),100)
  assert.equal(await focus.count(),0)
  assert.deepEqual(errors,[])
  console.log('PASS  direct site and AI diagnosis, active stream retry, bounded history, untagged route, viewer and mobile filters')
} finally {
  pending?.destroy()
  await browser?.close()
  if (gateway?.pid && gateway.exitCode===null && !gateway.signalCode) {
    const exit = once(gateway,'exit')
    gateway.kill('SIGINT')
    const timer = setTimeout(()=>gateway.kill('SIGKILL'),5000)
    await exit
    clearTimeout(timer)
  }
  for (const server of servers) if (server.listening) {
    server.closeAllConnections()
    await close(server)
  }
  await rm(base,{recursive:true,force:true})
}
