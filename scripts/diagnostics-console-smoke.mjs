// Only disposable loopback listeners are opened. Requests use a Host header
// so the documentation domains never require DNS resolution.
import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { randomBytes } from 'node:crypto'
import { once } from 'node:events'
import { mkdir, mkdtemp, rm } from 'node:fs/promises'
import { createServer, get } from 'node:http'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { setTimeout as sleep } from 'node:timers/promises'
import { chromium } from 'playwright-core'

const host = '127.0.0.1', domain = 'shop.example.org', clone = 'preview.example.org'
const monitor = 'status.example.org'
const base = await mkdtemp(join(tmpdir(),'gp-diagnose-'))
const screenshots = process.env.GATEPINE_SCREENSHOTS
const token = () => randomBytes(24).toString('hex')
const user = { username:'admin', password:token(), bootstrapToken:token() }
const servers = [], errors = [], hits = []
let gateway, browser, held
async function port(server) {
  servers.push(server)
  server.listen(0,host)
  await once(server,'listening')
  return server.address().port
}
const close = server => new Promise(done => server.close(done))
const origin = name => createServer((req,res) => {
  hits.push(name + ' ' + req.url)
  if (req.url === '/stream') {
    held = res
    res.writeHead(200,{'Content-Type':'text/event-stream'})
    return res.write('data: first\n\n')
  }
  if (req.url === '/offline') return res.writeHead(503).end('maintenance')
  res.end(name)
})
const desktop = {width:1440,height:950}, mobile = {width:390,height:844}
try {
  const plugins = join(base,'plugins')
  await mkdir(plugins,{mode:0o700})
  const a = await port(origin('east')), b = await port(origin('west'))
  const pending = createServer(), manager = createServer()
  const listener = await port(pending), endpoint = host + ':' + await port(manager)
  const admin = 'http://' + endpoint
  const env = Object.fromEntries(Object.entries(process.env).filter(([k]) => !k.startsWith('GATEPINE_')))
  await close(manager)
  gateway = spawn(resolve(process.argv[2] || 'target/debug/gatepine'),[
    '--data-dir',join(base,'data'),'--admin',endpoint,
  ],{cwd:base,stdio:'inherit',env:{
    ...env,GATEPINE_BOOTSTRAP_TOKEN:user.bootstrapToken,GATEPINE_PLUGIN_DIR:plugins,
    GATEPINE_POOL_IDLE:'1',GATEPINE_POOL_KEYS:'1',
  }})
  await once(gateway,'spawn')
  for (let i=0; ; i++) {
    if (gateway.exitCode !== null || gateway.signalCode) throw Error('gateway exited before becoming ready')
    if ((await fetch(admin+'/healthz',{signal:AbortSignal.timeout(2000)}).catch(()=>null))?.ok) break
    assert.ok(i<150,'gateway did not become ready')
    await sleep(80)
  }
  let access
  async function api(path,body) {
    const response = await fetch(admin+'/admin/v1/'+path,{
      method:body ? 'POST' : 'GET', redirect:'error', signal:AbortSignal.timeout(10000),
      headers:{'Content-Type':'application/json',...(access && {Authorization:'Bearer '+access})},
      body:body && JSON.stringify(body),
    })
    assert.equal(response.status,200,path+' returned '+response.status)
    return response.json()
  }
  access = (await api('bootstrap',user)).token
  const route = {host:domain,listenerId:'http',action:'proxy',serviceId:'ledger',requestId:true}
  const config = {
    listeners:[{id:'http',bind:host,port:listener,protocol:'http'}],
    services:[{id:'ledger',note:'订单结算',protocol:'http',maxInFlight:1,endpoints:[
      {host,port:a,weight:1},{host,port:b,weight:1,drain:true},
    ]},{id:'monitor',protocol:'http',endpoints:[{host,port:b,weight:1}]}],
    routes:[
      {...route,id:'orders',pathPrefix:'/',note:'订单查询'},
      {...route,id:'settle',pathPrefix:'/private',policyIds:['identity']},
      {...route,id:'status',host:monitor,pathPrefix:'/',serviceId:'monitor'},
    ],
    // The empty plugin directory models an offline helper without external calls.
    policies:[{id:'identity',plugin:{id:'offline',report:true}}],
  }
  await close(pending)
  assert.equal((await api('publish',{baseRevision:0,config,reason:'建立隔离站点'})).revision,1)
  async function request(path,status=200,authority=domain) {
    const response = await new Promise((accept,reject) => {
      get({host,port:listener,path,headers:{Host:authority},agent:false,
        signal:AbortSignal.timeout(path === '/stream' ? 120000 : 10000)},accept).on('error',reject)
    })
    assert.equal(response.statusCode,status,path)
    const id = response.headers['x-request-id']
    assert.ok(id)
    const body = async () => {
      let data = ''
      for await (const chunk of response) data += chunk.toString()
      return data
    }
    if (path === '/stream') return {id, body}
    return {id,text:await body()}
  }
  const stream = await request('/stream')
  const busy = await request('/busy',503)
  const offlinePlugin = await request('/private',503)
  const baseline = await api('metrics')
  assert.equal(baseline.health.find(n=>n.endpoint===host+':'+a).inFlight,1)
  assert.equal(baseline.plugins.unavailable,1)
  assert.equal(baseline.logs.find(row=>row.requestId===busy.id)?.reason,'service_busy')
  assert.equal(baseline.logs.find(row=>row.requestId===offlinePlugin.id)?.reason,'plugin_unavailable')
  assert.deepEqual(hits,['east /stream'])

  browser = await chromium.launch({executablePath:process.env.CHROMIUM_PATH || undefined})
  const page = await browser.newPage({viewport:desktop,locale:'zh-CN'})
  page.setDefaultTimeout(12000)
  page.on('pageerror',err=>errors.push(err.name))
  page.on('response',res=>{
    if (res.status() >= 400) errors.push(res.status()+' '+new URL(res.url()).pathname)
  })
  const button = (name,scope=page)=>scope.getByRole('button',{name,exact:true})
  const region = (name,scope=page)=>scope.getByRole('region',{name,exact:true})
  const dialog = page.locator('dialog[open]')
  const logs = region('访问记录')
  const byID = sample => button('诊断 503 '+sample.id,logs)
  async function layouts(scope,name) {
    for (const [device,viewport] of [['desktop',desktop],['mobile',mobile]]) {
      await page.setViewportSize(viewport)
      await scope.scrollIntoViewIfNeeded()
      assert.ok(await page.evaluate(()=>document.documentElement.scrollWidth <= innerWidth+1),
        name+' page overflow on '+device)
      const excess = await scope.evaluate(el=>el.scrollWidth-el.clientWidth)
      assert.ok(excess<=1,name+' overflow '+excess+'px on '+device)
      if (screenshots) {
        await mkdir(screenshots,{recursive:true})
        await page.screenshot({path:join(screenshots,'diagnostics-'+name+'-'+device+'.png'),animations:'disabled'})
      }
    }
    await page.setViewportSize(desktop)
  }
  async function navigate(pageId) {
    const link = 'nav a[href="#'+pageId+'"]'
    await page.locator(link).click()
    await page.locator(link+'[aria-current=page]').waitFor()
  }
  async function publish(revision,reason) {
    await button('预览发布').click()
    await dialog.getByText('预检通过',{exact:true}).waitFor()
    await dialog.getByLabel('发布说明').fill(reason)
    const sent = page.waitForResponse(r=>r.url().endsWith('/publish'))
    await button('确认发布',dialog).click()
    assert.equal((await sent).status(),200)
    await dialog.waitFor({state:'hidden'})
    const live = await api('config')
    assert.equal(live.revision,revision)
    return live.config
  }
  await page.goto(admin)
  await page.locator('input[name=username]').fill(user.username)
  await page.locator('input[name=password]').fill(user.password)
  await page.locator('form button[type=submit]').click()
  const pools = region('回源连接池')
  await pools.getByText('未启用',{exact:true}).waitFor()
  await page.getByText('2 / 3 可调度',{exact:true}).waitFor()
  // Ask a second origin to displace the single pool key. Wait for a
  // distinct process second so the client can compute an interval rate.
  await sleep(1100)
  assert.equal((await request('/pulse',200,monitor)).text,'west')
  await button('刷新指标').click()
  await pools.getByText('有池键淘汰',{exact:true}).waitFor()
  assert.ok((await api('metrics')).upstreamPools.evicted >= 1)
  assert.ok(await pools.locator('svg[role=img] rect').count())
  await pools.getByText('判读建议').click()
  await layouts(pools,'pools')
  const plugin = region('插件运行')
  await plugin.locator('summary').click()
  await layouts(plugin,'plugins')
  await plugin.getByRole('button',{name:/调用失败 1/}).click()
  await byID(offlinePlugin).click()
  assert.match(await dialog.innerText(),/插件不可用/)
  assert.equal(await logs.getByLabel('按处理原因筛选').inputValue(),'plugin_unavailable')
  await page.keyboard.press('Escape')
  await dialog.waitFor({state:'hidden'})

  await navigate('services')
  await button('编辑',page.locator('tbody tr').filter({hasText:'订单结算'})).click()
  await button('查看线上状态',dialog).click()
  await dialog.getByText('在途 1',{exact:true}).waitFor()
  await dialog.getByLabel('节点 1 维护').check()
  await dialog.getByText(/全部节点均选中维护/).waitFor()
  await dialog.getByLabel('节点 2 维护').uncheck()
  await dialog.getByText('待解除维护',{exact:true}).waitFor()
  await layouts(dialog,'drain')
  await button('保存到草案',dialog).click()
  await dialog.waitFor({state:'hidden'})
  const changed = await publish(2,'东区节点维护')
  assert.deepEqual(changed.services[0].endpoints.map(e=>!!e.drain),[true,false])
  const draining = (await api('metrics')).health.find(n=>n.endpoint===host+':'+a)
  assert.ok(draining.drain && draining.inFlight===1)
  held.end('data: final\n\n')
  assert.equal(await stream.body(),'data: first\n\ndata: final\n\n')
  const upstream = await request('/offline',503)
  assert.equal(upstream.text,'maintenance')
  assert.deepEqual(hits,['east /stream','west /pulse','west /offline'])
  assert.equal((await api('metrics')).logs.find(row=>row.requestId===stream.id)?.revision,1)

  await navigate('overview')
  await button('刷新指标').click()
  await region('回源连接池').getByText(/累计新增|窗口内新增/).waitFor()
  await button('有上游地址的错误').click()
  await byID(upstream).click()
  const diagnose = page.getByRole('dialog',{name:'请求诊断'})
  assert.match(await diagnose.innerText(),/上游返回了该错误/)
  assert.ok((await diagnose.innerText()).includes(host+':'+b))
  await layouts(diagnose,'request')
  await button('筛选同类记录',diagnose).click()
  await dialog.waitFor({state:'hidden'})
  for (const [field,value] of [['按命中服务筛选','ledger'],['按配置版本筛选','2'],['按处理原因筛选','upstream']]) {
    assert.equal(await logs.getByLabel(field).inputValue(),value)
  }
  await button('清除筛选',logs).click()
  await byID(busy).click()
  assert.match(await diagnose.innerText(),/在途名额已满/)
  await page.keyboard.press('Escape')
  await dialog.waitFor({state:'hidden'})

  await navigate('sites')
  await button(domain).click()
  const samples = region('线上采样',dialog)
  await samples.getByText('ID '+upstream.id,{exact:true}).waitFor()
  assert.match(await samples.innerText(),/503.*上游响应/)
  assert.ok(!(await samples.innerText()).includes(busy.id))
  await button('刷新站点采样',samples).click()
  await samples.getByText('ID '+upstream.id,{exact:true}).waitFor()
  await samples.getByText('上游调度与在途请求',{exact:true}).click()
  await samples.getByText('维护中',{exact:true}).waitFor()
  await layouts(dialog,'site')
  await button('复制站点',dialog).click()
  const hostname = dialog.getByLabel('新域名',{exact:true})
  const accept = dialog.getByRole('checkbox',{name:/我已核对共享的监听器/})
  const save = button('复制到草案',dialog)
  await hostname.fill(domain)
  await dialog.getByText(/该域名已绑定本入口/).waitFor()
  assert.ok(await save.isDisabled())
  await hostname.fill('other.example.org')
  await accept.check()
  await hostname.fill(clone)
  assert.ok(!await accept.isChecked() && await save.isDisabled())
  await dialog.getByText(/新流量也会经过策略引用的插件 offline/).waitFor()
  await accept.check()
  await layouts(dialog,'copy')
  await save.click()
  await dialog.waitFor({state:'hidden'})
  assert.equal((await api('config')).revision,2)
  await button(clone).click()
  await region('线上采样',dialog).getByText(/此入口和域名尚未发布/).waitFor()
  await page.keyboard.press('Escape')
  await dialog.waitFor({state:'hidden'})
  const live = await publish(3,'新增预览站点')
  assert.deepEqual(live.services,changed.services)
  assert.deepEqual(live.policies,changed.policies)
  assert.equal(new Set(live.routes.map(r=>r.id)).size,5)
  const copied = live.routes.filter(r=>r.host===clone)
  assert.equal(copied.length,2)
  assert.deepEqual(copied.find(r=>r.pathPrefix==='/private').policyIds,['identity'])
  assert.equal((await request('/new',200,clone)).text,'west')
  const blocked = await request('/private',503,clone)
  assert.deepEqual(hits,['east /stream','west /pulse','west /offline','west /new'])

  // Confirm the dialog keeps one record as the independently polled window
  // rotates. This exercises the real 100-row limit, without a metrics stub.
  await navigate('logs')
  await button('刷新指标').click()
  await byID(blocked).click()
  for (let n=0; n<101; n++) assert.equal((await request('/recent',200,monitor)).text,'west')
  await page.locator('table[aria-label=访问日志] button[aria-label="诊断 503 '+blocked.id+'"]').waitFor({state:'detached'})
  assert.equal(await page.locator('table[aria-label=访问日志] tbody tr').count(),100)
  assert.ok((await diagnose.innerText()).includes(blocked.id))
  await page.keyboard.press('Escape')
  assert.deepEqual(errors,[])
  console.log('PASS  UI desktop/mobile pool, plugin, live drain, 503 diagnosis and site copy')
} finally {
  if (held && !held.writableEnded) held.end()
  await browser?.close()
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
