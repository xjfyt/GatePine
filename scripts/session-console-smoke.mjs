// No host ports are published. Exercise the embedded UI with a live TCP
// tunnel, HTTP/2 trailers and trailers-only replies on disposable loopback.
import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { randomBytes } from 'node:crypto'
import { once } from 'node:events'
import { mkdir, mkdtemp, rm } from 'node:fs/promises'
import { connect as h2, createServer as h2Server } from 'node:http2'
import { connect, createServer } from 'node:net'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { setTimeout as sleep } from 'node:timers/promises'
import { chromium } from 'playwright-core'

const host = '127.0.0.1', domain = 'rpc.example.org'
const base = await mkdtemp(join(tmpdir(),'gp-session-'))
const desktop = {width:1440,height:920}, mobile = {width:375,height:810}
const secret = () => randomBytes(24).toString('hex')
const user = {username:'admin',password:secret(),bootstrapToken:secret()}
const errors = [], servers = [], sockets = new Set()
let gateway, browser, rpc, held
const deadline = () => ({signal:AbortSignal.timeout(10000)})
async function open(server) {
  servers.push(server)
  server.on('connection',socket=>{
    sockets.add(socket)
    socket.once('close',()=>sockets.delete(socket))
  })
  server.listen(0,host)
  await once(server,'listening',deadline())
  return server.address().port
}
const close = server => new Promise(done => server.close(done))

try {
  const echo = await open(createServer(socket=>socket.pipe(socket)))
  const origin = h2Server()
  const target = await open(origin)
  origin.on('stream',(stream,headers)=>{
    const code = headers[':path'].split('/').at(-1)
    const head = {':status':200,'content-type':'application/grpc'}
    stream.resume()
    stream.on('end',()=>{
      if (code !== '0') return stream.respond({...head,'grpc-status':code},{endStream:true})
      stream.respond(head,{waitForTrailers:true})
      stream.once('wantTrailers',()=>stream.sendTrailers({'grpc-status':'0'}))
      stream.end(Buffer.alloc(5))
    })
  })
  const manager = createServer(), listener = createServer(), port = createServer()
  const tcp = await open(port), http = await open(listener), endpoint = host + ':' + await open(manager)
  const admin = 'http://' + endpoint
  await close(manager)
  const env = Object.fromEntries(Object.entries(process.env).filter(([k])=>!k.startsWith('GATEPINE_')))
  gateway = spawn(resolve(process.argv[2] || 'target/debug/gatepine'),['--data-dir',join(base,'data'),'--admin',endpoint],{
    cwd:base,stdio:'inherit',env:{...env,GATEPINE_BOOTSTRAP_TOKEN:user.bootstrapToken},
  })
  await once(gateway,'spawn',deadline())
  for (let i=0; ; i++) {
    if (gateway.exitCode !== null || gateway.signalCode) throw Error('gateway exited before becoming ready')
    if ((await fetch(admin+'/healthz',deadline()).catch(()=>null))?.ok) break
    assert.ok(i<150,'gateway did not become ready')
    await sleep(80)
  }
  let token
  async function api(path,body) {
    const response = await fetch(admin+'/admin/v1/'+path,{
      method:body ? 'POST' : 'GET',redirect:'error',...deadline(),
      headers:{'Content-Type':'application/json',...(token && {Authorization:'Bearer '+token})},
      body:body && JSON.stringify(body),
    })
    assert.equal(response.status,200,path+' returned '+response.status)
    return response.json()
  }
  token = (await api('bootstrap',user)).token
  const config = {
    listeners:[{id:'http',bind:host,protocol:'http',port:http},{id:'tcp',bind:host,protocol:'tcp',port:tcp}],
    services:[
      {id:'echo',protocol:'tcp',endpoints:[{host,port:echo,weight:1}]},
      {id:'rpc',protocol:'h2c',endpoints:[{host,port:target,weight:1}]},
    ],
    routes:[
      {id:'echo',listenerId:'tcp',action:'proxy',serviceId:'echo'},
      {id:'rpc',listenerId:'http',host:domain,pathPrefix:'/probe.Service',action:'proxy',serviceId:'rpc',requestId:true},
    ],
  }
  await Promise.all([close(port),close(listener)])
  assert.equal((await api('publish',{baseRevision:0,config,reason:'隔离会话和调用状态演练'})).revision,1)

  browser = await chromium.launch({executablePath:process.env.CHROMIUM_PATH || undefined})
  const page = await browser.newPage({viewport:desktop,locale:'zh-CN'})
  page.setDefaultTimeout(10000)
  page.on('pageerror',err=>errors.push(err.name))
  const region = name=>page.getByRole('region',{name,exact:true})
  const button = (name,scope=page)=>scope.getByRole('button',{name,exact:true})
  const refresh = async () => {
    const ready = page.waitForResponse(r=>r.url().endsWith('/metrics'))
    await button('刷新指标').click()
    assert.equal((await ready).status(),200)
  }
  async function layouts(scope,name) {
    for (const [label,viewport] of [['desktop',desktop],['mobile',mobile],['compact',{width:320,height:730}]]) {
      await page.setViewportSize(viewport)
      await scope.scrollIntoViewIfNeeded()
      assert.ok(await page.evaluate(()=>document.documentElement.scrollWidth <= innerWidth+1),name+' page overflow on '+label)
      assert.ok(await scope.evaluate(el=>el.scrollWidth<=el.clientWidth+1),name+' overflow on '+label)
      if (process.env.GATEPINE_SCREENSHOTS) {
        await mkdir(process.env.GATEPINE_SCREENSHOTS,{recursive:true})
        await page.screenshot({path:join(process.env.GATEPINE_SCREENSHOTS,'sessions-'+name+'-'+label+'.png'),animations:'disabled'})
      }
    }
    await page.setViewportSize(desktop)
  }
  await page.goto(admin)
  await page.locator('input[name=username]').fill(user.username)
  await page.locator('input[name=password]').fill(user.password)
  await page.locator('form button[type=submit]').click()
  const sessions = region('会话时长'), calls = region('gRPC 调用'), logs = region('访问记录')
  await region('运行指标').waitFor()
  assert.equal(await sessions.count(),0)
  assert.equal(await calls.count(),0)
  held = connect(tcp,host)
  await once(held,'connect',deadline())
  held.write('stream')
  assert.equal((await once(held,'data',deadline()))[0].toString(),'stream')
  await refresh()
  await sessions.waitFor()
  assert.deepEqual(await sessions.locator('tbody td').allTextContents(),['1','0','—','—'])
  assert.equal(await sessions.getByText('UDP').count(),0)
  assert.equal(await button('查看流量趋势').getAttribute('aria-pressed'),'true')
  await page.locator('.traffic').getByText('6 B',{exact:true}).first().waitFor()
  assert.equal(await page.getByText('响应状态',{exact:true}).count(),0)
  await button('查看延迟趋势').click()
  await page.getByText('暂无 HTTP 耗时样本',{exact:true}).waitFor()
  assert.equal(await page.getByText('HTTP 耗时分布',{exact:true}).count(),0)
  await layouts(sessions,'tcp')
  held.end()
  await once(held,'close',deadline())
  await refresh()
  await page.getByText('响应状态',{exact:true}).waitFor()
  await page.getByText('暂无 HTTP 耗时样本',{exact:true}).waitFor()
  assert.doesNotMatch(await sessions.locator('tbody').innerText(),/—/)

  rpc = h2('http://'+host+':'+http)
  await once(rpc,'connect',deadline())
  for (const code of ['0','14','3','7','8']) {
    const request = rpc.request({':authority':domain,':path':'/probe.Service/'+code,':method':'POST','content-type':'application/grpc',te:'trailers'})
    let received
    request.on('response',headers=>{
      assert.equal(headers[':status'],200)
      received = headers['grpc-status']
    })
    request.on('trailers',headers=>{received = headers['grpc-status']})
    request.resume()
    request.end(Buffer.alloc(5))
    await once(request,'end',deadline())
    assert.equal(received,code)
  }
  const metrics = await api('metrics')
  assert.equal(metrics.grpc.requests,5)
  assert.equal(metrics.grpc.errors,4)
  assert.equal(metrics.http.samples,5)
  assert.equal(metrics.sessions.find(r=>r.protocol==='TCP').completed,1)
  await refresh()
  await calls.waitFor()
  await page.getByText('HTTP 耗时分布',{exact:true}).waitFor()
  assert.match(await region('运行指标').innerText(),/HTTP P95/)
  assert.match(await calls.innerText(),/80%/)
  assert.doesNotMatch(await sessions.locator('tbody').innerText(),/—/)
  await button('全部 5 种状态',calls).click()
  await layouts(calls,'grpc')
  await calls.getByRole('button',{name:/14 · 服务不可用/}).click()
  await logs.waitFor()
  const rows = logs.locator('tbody tr')
  const selected = logs.getByLabel('按 gRPC 状态筛选')
  assert.equal(await selected.inputValue(),'14')
  assert.equal(await rows.count(),1)
  await logs.getByLabel('按状态码筛选').selectOption('2')
  await rows.getByRole('button',{name:/诊断 200/}).click()
  const dialog = page.locator('dialog[open]')
  assert.match(await dialog.innerText(),/gRPC 14 · 服务不可用 · 调用失败/)
  // No management page was opened. The dialog still needs its shared styles.
  assert.ok((await button('筛选同类记录',dialog).boundingBox()).height>=30,'dialog styles missing on direct log visit')
  await layouts(dialog,'diagnosis')
  await button('筛选同类记录',dialog).click()
  assert.equal(await selected.inputValue(),'14')
  await button('清除筛选',logs).click()
  await selected.selectOption('all')
  await logs.getByLabel('按状态码筛选').selectOption('error')
  assert.equal(await rows.count(),4)
  await layouts(logs,'errors')
  await page.locator('nav a[href="#overview"]').click()
  await button('错误 4',calls).click()
  assert.equal(await selected.inputValue(),'all')
  assert.equal(await rows.count(),4)
  await page.locator('nav a[href="#sites"]').click()
  await button(domain).click()
  const samples = region('线上采样')
  await samples.getByText('200 · gRPC 8 · 资源耗尽 · 上游响应',{exact:true}).waitFor()
  assert.equal(await samples.locator('.stats b').nth(1).textContent(),'4')
  await layouts(dialog,'site')
  assert.deepEqual(errors,[])
  console.log('PASS  TCP active/completed, HTTP-only latency, gRPC filters, diagnosis and site errors on desktop and mobile')
} finally {
  held?.destroy()
  rpc?.destroy()
  await browser?.close()
  for (const socket of sockets) socket.destroy()
  if (gateway?.pid && gateway.exitCode===null && !gateway.signalCode) {
    const exit = once(gateway,'exit')
    gateway.kill('SIGINT')
    const timer = setTimeout(()=>gateway.kill('SIGKILL'),5000)
    await exit
    clearTimeout(timer)
  }
  for (const server of servers) if (server.listening) await close(server)
  await rm(base,{recursive:true,force:true})
}
