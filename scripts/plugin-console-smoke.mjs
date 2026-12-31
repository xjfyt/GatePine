// Run with node scripts/plugin-console-smoke.mjs [gatepine]. All listeners and state are local.
import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { randomBytes } from 'node:crypto'
import { once } from 'node:events'
import { mkdir, mkdtemp, realpath, rm } from 'node:fs/promises'
import { createServer, get } from 'node:http'
import { createServer as unixServer } from 'node:net'
import { join, resolve } from 'node:path'
import { setTimeout as sleep } from 'node:timers/promises'
import { chromium } from 'playwright-core'

const host = '127.0.0.1', domain = 'orders.example.org'
const base = await mkdtemp(join(await realpath('/tmp'),'gp-plugin-'))
const plugins = join(base,'run'), screenshots = process.env.GATEPINE_SCREENSHOTS
const secret = () => randomBytes(24).toString('hex')
const owner = {username:'admin',password:secret(),bootstrapToken:secret()}
const viewer = {username:'reader',password:secret(),role:'viewer'}
const servers = [], errors = [], calls = []
let browser, gateway, held
async function port(server) {
  servers.push(server)
  server.listen(0,host)
  await once(server,'listening')
  return server.address().port
}
const close = server => new Promise(done => server.close(done))

// Allow the v1 request. Close without acknowledging finish so the real gateway retries.
function meter(socket) {
  socket.on('error',err => errors.push(err.name))
  socket.setTimeout(5000,() => socket.destroy())
  let frame = Buffer.alloc(0)
  socket.on('data',chunk => {
    frame = Buffer.concat([frame,chunk])
    if (frame.length < 4) return
    const length = frame.readUInt32BE()
    assert.ok(length > 0 && length <= 16384)
    if (frame.length < 4 + length) return
    const {kind,version,requestId} = JSON.parse(frame.subarray(4).toString())
    calls.push(kind)
    if (kind === 'finish') return socket.end()
    const body = Buffer.from(JSON.stringify({version,requestId,action:'allow'}))
    const header = Buffer.alloc(4)
    header.writeUInt32BE(body.length)
    socket.end(Buffer.concat([header,body]))
  })
}

try {
  await mkdir(plugins,{mode:0o700})
  const old = unixServer(meter)
  servers.push(old)
  old.listen(join(plugins,'meter-v1.sock'))
  await once(old,'listening')
  const origin = await port(createServer((_,res) => {
    held = res
    res.writeHead(200,{'Content-Type':'text/event-stream'})
    res.write('data: first\n\n')
  }))
  const manager = createServer(), pending = createServer()
  const endpoint = host + ':' + await port(manager), listener = await port(pending)
  const admin = 'http://' + endpoint
  const env = Object.fromEntries(Object.entries(process.env).filter(([key]) => !key.startsWith('GATEPINE_')))
  await close(manager)
  gateway = spawn(resolve(process.argv[2] || 'target/debug/gatepine'),[
    '--data-dir',join(base,'data'),'--admin',endpoint,
  ],{cwd:base,stdio:'inherit',env:{
    ...env,GATEPINE_BOOTSTRAP_TOKEN:owner.bootstrapToken,GATEPINE_PLUGIN_DIR:plugins,
  }})
  await once(gateway,'spawn')
  for (let i=0;;i++) {
    assert.ok(i<150 && gateway.exitCode===null && !gateway.signalCode,'gateway unavailable')
    if ((await fetch(admin+'/healthz',{signal:AbortSignal.timeout(1000)}).catch(()=>null))?.ok) break
    await sleep(80)
  }
  let token
  async function api(path,body,method=body?'POST':'GET') {
    const response = await fetch(admin+'/admin/v1/'+path,{
      method,redirect:'error',signal:AbortSignal.timeout(10000),
      headers:{'Content-Type':'application/json',...(token && {Authorization:'Bearer '+token})},
      body:body && JSON.stringify(body),
    })
    assert.equal(response.status,200,path+' returned '+response.status)
    return response.json()
  }
  token = (await api('bootstrap',owner)).token
  await api('users/'+viewer.username,{role:viewer.role,password:viewer.password},'PUT')
  const config = {
    listeners:[{id:'web',bind:host,protocol:'http',port:listener}],
    services:[{id:'ledger',protocol:'http',endpoints:[{host,port:origin}]}],
    policies:[
      {id:'pay',plugin:{id:'meter-v1',report:true,timeoutMs:3000}},
      ...Array.from({length:20},(_,i) => ({id:'unused-'+i,plugin:{id:'z'.repeat(30)+String(i).padStart(2,'0')}})),
    ],
    routes:[{id:'orders',listenerId:'web',action:'proxy',serviceId:'ledger',host:domain,pathPrefix:'/',policyIds:['pay']}],
  }
  await close(pending)
  await api('publish',{baseRevision:0,config,reason:'测试插件换版'})
  const request = () => new Promise((accept,reject) => {
    get({host,port:listener,path:'/stream',agent:false,headers:{Host:domain},signal:AbortSignal.timeout(120000)},
      accept).on('error',reject)
  })
  const stream = await request()
  assert.equal(stream.statusCode,200)
  stream.resume()
  const desktop = {width:1440,height:950}
  browser = await chromium.launch({executablePath:process.env.CHROMIUM_PATH || undefined})
  const page = await browser.newPage({viewport:desktop,locale:'zh-CN'})
  page.setDefaultTimeout(15000)
  let reads = 0, writes = 0
  page.on('request',r => {
    if (r.url().endsWith('/admin/v1/metrics/plugins')) reads++
    if (/\/admin\/v1\/(publish|rollback)$/.test(r.url())) writes++
  })
  page.on('pageerror',e => errors.push(e.name))
  page.on('dialog',d => d.accept())
  const button = (name,root=page) => root.getByRole('button',{name,exact:true})
  const dialog = page.locator('dialog[open]')
  const click = name => button(name,dialog).click()
  const see = text => dialog.getByText(text,{exact:true}).first().waitFor()
  const open = () => button('插件状态').click()
  async function login(user) {
    await page.locator('input[name=username]').fill(user.username)
    await page.locator('input[name=password]').fill(user.password)
    await page.locator('form button[type=submit]').click()
    await page.locator('nav a[href="#policies"]').click()
    await button('插件状态').waitFor()
  }
  async function capture(name) {
    for (const width of [320,375,1440]) {
      await page.setViewportSize({width,height:width<400?800:950})
      for (const selector of ['.gp-ops .ops-tools','dialog[open]','dialog[open] .op-fields','dialog[open] .list']) {
        assert.ok(await page.locator(selector).evaluate(el => el.scrollWidth<=el.clientWidth+1 && el.clientWidth<=innerWidth),
          name+' overflows '+selector+' at '+width)
      }
      if (screenshots) {
        await mkdir(screenshots,{recursive:true})
        await page.screenshot({path:join(screenshots,'plugins-'+name+'-'+width+'.png')})
      }
    }
  }
  await page.goto(admin)
  await login(owner)
  assert.equal(reads,0)
  await button('pay · 插件 · meter-v1').click()
  await dialog.getByLabel('插件标识',{exact:true}).fill('local-only')
  await click('保存到草案')
  assert.equal(reads,0)
  await open()
  await see('已配置，未观察')
  await click('查看插件 meter-v1')
  await see('pay · orders')
  await see('报告占用 1')
  await capture('live')
  await click('下一页')
  await click('查看插件 '+'z'.repeat(30)+'19')
  await see('unused-19 · 未绑定路由')
  await click('当前草案')
  await click('查看插件 local-only')
  await see('pay · orders')
  assert.equal(await dialog.getByText(/报告占用/).count(),0)
  await click('已发布')
  assert.equal(reads,1)
  assert.deepEqual(calls,['authorize'])

  // A second publisher switches to a missing v2 socket while the original response is open.
  config.policies[0].plugin.id = 'meter-v2'
  await api('publish',{baseRevision:1,config,reason:'测试换版后旧流继续'})
  const offline = await request()
  assert.equal(offline.statusCode,503)
  offline.resume()
  await click('刷新插件状态')
  await button('查看插件 meter-v1',dialog).getByText('已移除',{exact:true}).waitFor()
  const search = dialog.getByLabel('搜索插件、策略或路由')
  await search.fill('orders')
  await click('查看插件 meter-v2')
  await see('插件离线')
  assert.equal(await button('查看插件 meter-v1',dialog).count(),0)
  await search.fill('')
  await dialog.getByLabel('插件状态筛选').selectOption('removed')
  await click('查看插件 meter-v1')
  await see('报告占用 1')
  assert.equal(await dialog.getByText('pay · orders',{exact:true}).count(),0)
  await capture('drain')
  const finished = once(stream,'end')
  held.end('data: end\n\n')
  await finished
  for (let i=0;;i++) {
    assert.ok(i<100,'report not finalized')
    if ((await api('metrics/plugins')).rows.some(row => row.id==='meter-v1' && row.reportFailed===1)) break
    await sleep(50)
  }
  await click('刷新插件状态')
  await see('报告未确认 1')
  await see('报告占用 0')
  await see(/有报告最终未获确认/)
  assert.deepEqual(calls,['authorize','finish','finish','finish'])
  await click('当前草案')
  await see('local-only')
  await page.keyboard.press('Escape')
  await button('退出登录').click()
  await login(viewer)
  assert.equal(await button('新建策略').count(),0)
  await open()
  await button('查看插件 meter-v1',dialog).getByText('已移除',{exact:true}).waitFor()
  assert.equal(await button('当前草案',dialog).count(),0)
  assert.equal(await dialog.locator('[type=submit]').count(),0)
  assert.equal(reads,4)

  // Two isolated UI fixtures after the real exchange. A failed refresh must drop old readings.
  const endpointPattern = '**/admin/v1/metrics/plugins'
  await page.route(endpointPattern,route => route.fulfill({status:403,json:{error:'测试读取失败'}}),{times:1})
  await click('刷新插件状态')
  await see('测试读取失败')
  assert.equal(await dialog.getByText('meter-v1',{exact:true}).count(),0)
  await page.route(endpointPattern,route => route.fulfill({json:{
    enabled:false,revision:2,capacity:512,evictions:0,rows:[],
  }}),{times:1})
  await click('刷新插件状态')
  await see('实例未启用插件')
  await see(/GATEPINE_PLUGIN_DIR/)
  assert.equal(reads,6)
  assert.equal(writes,0)
  assert.deepEqual(errors,[])
  console.log('PASS  UI plugin snapshots, draft isolation, old stream, report failure, pagination, viewer and mobile')
} finally {
  if (held && !held.writableEnded) held.end()
  await browser?.close()
  if (gateway?.pid && gateway.exitCode===null && !gateway.signalCode) {
    const stopped = once(gateway,'exit')
    gateway.kill('SIGINT')
    await stopped
  }
  for (const server of servers) if (server.listening) await close(server)
  await rm(base,{recursive:true,force:true})
}
