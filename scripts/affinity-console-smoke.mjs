// Run against an embedded console. Only this script's temporary gateway,
// generated credentials and loopback origins are used.
import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { randomBytes } from 'node:crypto'
import { once } from 'node:events'
import { mkdir, mkdtemp, rm } from 'node:fs/promises'
import { createServer } from 'node:http'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { setTimeout as sleep } from 'node:timers/promises'
import { chromium } from 'playwright-core'

const host = '127.0.0.1'
const secret = () => randomBytes(24).toString('hex')
const owner = {username:'owner',password:secret(),bootstrapToken:secret()}
const viewer = {username:'reader',password:secret(),role:'viewer'}
const key = secret(), replacement = secret()
const base = await mkdtemp(join(tmpdir(),'gatepine-affinity-ui-'))
const errors = [], origins = [], hits = []
let gateway, browser, token

async function listen(handler) {
  const server = createServer(handler)
  origins.push(server)
  server.listen(0,host)
  await once(server,'listening')
  return server
}
const close = server => new Promise(done=>server.close(done))
const call = (url,options = {}) => fetch(url,{redirect:'error',signal:AbortSignal.timeout(10000),...options})
const desktop = {width:1440,height:950}

try {
  const endpoints = []
  for (const name of ['one','two','other']) {
    const origin = await listen((req,res)=>{
      if (req.headers.authorization || req.headers['x-api-key']) errors.push('upstream received credentials')
      hits.push(name)
      res.end(name)
    })
    endpoints.push({host,port:origin.address().port})
  }
  const control = await listen(), site = await listen()
  const endpoint = host+':'+control.address().port
  const admin = 'http://'+endpoint
  const data = 'http://'+host+':'+site.address().port+'/orders'
  const config = {
    listeners:[{id:'web',bind:host,port:site.address().port,protocol:'http'}],
    services:[
      {id:'stable',protocol:'http',endpoints:endpoints.slice(0,2)},
      {id:'trial',protocol:'http',endpoints:endpoints.slice(2),denyIps:['192.0.2.5']},
    ],
    policies:[{id:'users',consumers:[{id:'orchid',keyEnvs:['GATEPINE_KEY_BUSINESS','GATEPINE_KEY_REPLACEMENT']}]}],
    routes:[{id:'orders',host,listenerId:'web',serviceId:'stable',action:'proxy',pathPrefix:'/orders'}],
  }
  await close(control)
  const env = Object.fromEntries(Object.entries(process.env).filter(([k])=>!k.startsWith('GATEPINE_')))
  gateway = spawn(resolve(process.argv[2] || 'target/debug/gatepine'),['--data-dir',base,'--admin',endpoint],{
    cwd:base,stdio:'inherit',env:{...env,GATEPINE_BOOTSTRAP_TOKEN:owner.bootstrapToken,
      GATEPINE_KEY_BUSINESS:key,GATEPINE_KEY_REPLACEMENT:replacement},
  })
  await once(gateway,'spawn')
  for (let i=0; ; i++) {
    assert.ok(i<120 && gateway.exitCode===null && !gateway.signalCode,'gateway unavailable')
    if ((await call(admin+'/healthz',{signal:AbortSignal.timeout(1000)}).catch(()=>null))?.ok) break
    await sleep(75)
  }
  async function api(path,body,method = body?'POST':'GET') {
    const reply = await call(admin+'/admin/v1/'+path,{
      method,headers:{'Content-Type':'application/json',...(token && {Authorization:'Bearer '+token})},
      body:body && JSON.stringify(body),
    })
    assert.equal(reply.status,200,path+' returned '+reply.status)
    return reply.json()
  }
  token = (await api('bootstrap',owner)).token
  await api('users/'+viewer.username,{role:viewer.role,password:viewer.password},'PUT')
  await close(site)
  await api('publish',{baseRevision:0,config,reason:'订单服务基线'})

  browser = await chromium.launch({executablePath:process.env.CHROMIUM_PATH || undefined})
  const button = (name,root) => root.getByRole('button',{name,exact:true})
  const row = page => page.locator('tbody tr').filter({hasText:'orders'})
  async function login(user) {
    const p = await browser.newPage({viewport:desktop,locale:'zh-CN'})
    p.setDefaultTimeout(12000)
    p.on('pageerror',e=>errors.push(e.name))
    p.on('dialog',d=>d.accept())
    await p.goto(admin)
    await p.locator('input[name=username]').fill(user.username)
    await p.locator('input[name=password]').fill(user.password)
    await p.locator('form button[type=submit]').click()
    await p.locator('nav a[href="#routes"]').click()
    await button('试算',row(p)).waitFor()
    return p
  }
  const page = await login(owner)
  const dialog = page.locator('dialog[open]')
  const edit = () => button('编辑',row(page)).click()
  const group = dialog.getByRole('combobox',{name:'分组依据'})
  const check = name => dialog.getByRole('checkbox',{name})
  const sticky = check('保持上游节点'), rollout = check('启用灰度分流')
  const save = button('保存到草案',dialog)
  const capture = async (name,target) => {
    for (const width of [320,375,1440]) {
      await page.setViewportSize({width,height:width<400?800:950})
      await target.evaluate(el=>el.scrollIntoView({block:'center'}))
      for (const item of [dialog,target])
        assert.ok(await item.evaluate(el=>el.scrollWidth<=el.clientWidth+1 && el.clientWidth<=innerWidth),
          name+' overflows at '+width)
      if (process.env.GATEPINE_SCREENSHOTS) {
        await mkdir(process.env.GATEPINE_SCREENSHOTS,{recursive:true})
        await page.screenshot({path:join(process.env.GATEPINE_SCREENSHOTS,'affinity-'+name+'-'+width+'.png')})
      }
    }
  }
  const saveDraft = async () => {
    await save.click()
    await dialog.waitFor({state:'hidden'})
  }
  async function publish(expected,text) {
    await button('预览发布',page).click()
    await dialog.getByText('预检通过',{exact:true}).waitFor()
    await dialog.locator('.item small').filter({hasText:text}).first().waitFor()
    await dialog.getByLabel('发布说明').fill(text)
    await button('确认发布',dialog).click()
    await dialog.waitFor({state:'hidden'})
    const live = await api('config')
    assert.equal(live.revision,expected)
    return live.config.routes[0]
  }
  await edit()
  assert.equal(await group.inputValue(),'')
  await rollout.check()
  await dialog.getByRole('combobox',{name:'灰度服务'}).selectOption('trial')
  await dialog.getByLabel('灰度比例（%）').fill('10')
  await group.selectOption('clientIp')
  assert.ok(!await sticky.isChecked())
  await rollout.uncheck()
  assert.ok(await save.isDisabled())
  await sticky.check()
  assert.ok(await save.isEnabled())
  await rollout.check()
  await button('静态文件',dialog).click()
  await button('移除分组设置',dialog).waitFor()
  assert.ok(await save.isDisabled())
  await button('反向代理',dialog).click()
  assert.ok(await sticky.isChecked())
  await capture('split',dialog.locator('section.rollout'))
  await saveDraft()
  assert.ok(!(await api('config')).config.routes[0].affinity)
  await button('试算',row(page)).click()
  const sample = dialog.locator('.sim-result')
  async function simulate(ip) {
    await dialog.getByLabel('直接连接 IP（选填）').fill(ip)
    const reply = page.waitForResponse('**/admin/v1/simulate')
    await button('开始试算',dialog).click()
    const plan = await (await reply).json()
    await sample.locator('.affinity').waitFor()
    return plan.affinity
  }
  assert.equal((await simulate('')).candidateServiceId,undefined)
  assert.equal((await simulate('192.0.2.1')).candidateServiceId,'stable')
  assert.equal((await simulate('192.0.2.5')).candidateServiceId,'trial')
  await sample.locator('.candidate').getByText('403 拒绝').waitFor()
  await capture('decision',sample.locator('.decision-detail'))
  await button('加入样例',dialog).click()
  await button('对照全部',dialog).click()
  await dialog.locator('.samples .pair .candidate').getByText('403 拒绝').waitFor()
  await button('关闭',dialog.locator('form')).click()
  assert.deepEqual(hits,[])
  const first = await publish(2,'按来源 IP 分流')
  assert.deepEqual(first.affinity,{source:'clientIp',sticky:true})

  await edit()
  await group.selectOption('consumer')
  assert.ok(await sticky.isDisabled() && await sticky.isChecked() && await save.isDisabled())
  await dialog.getByText(/部分灰度请选择/).waitFor()
  await rollout.uncheck()
  assert.ok(await save.isDisabled())
  await check(/users/).check()
  await capture('consumer',dialog.locator('section.rollout'))
  await saveDraft()
  const second = await publish(3,'按调用方保持节点')
  assert.deepEqual(second.affinity,{source:'consumer',sticky:true})
  assert.ok(!second.canaryPercent && !second.canaryServiceId)
  // Ordinary proxy consumers require X-API-Key. The AI adapter's alternative
  // Bearer syntax must not silently become an identity on an HTTP route.
  const denied = await call(data,{headers:{Authorization:'Bearer '+key}})
  assert.equal(denied.status,401)
  await denied.arrayBuffer()
  assert.equal(hits.length,0)
  for (const credential of [key,replacement,key,replacement]) {
    const reply = await call(data,{headers:{'X-API-Key':credential}})
    assert.equal(reply.status,200)
    assert.match(await reply.text(),/^(one|two)$/)
  }
  assert.equal(hits.length,4)
  assert.equal(new Set(hits).size,1)
  const reader = await login(viewer)
  assert.equal(await button('编辑',row(reader)).count(),0)
  await button('试算',row(reader)).click()
  const readDialog = reader.locator('dialog[open]')
  await button('开始试算',readDialog).click()
  await readDialog.getByText(/在线认证后按调用方选择节点/).waitFor()
  assert.equal(hits.length,4)
  await reader.close()

  await edit()
  await check(/users/).uncheck()
  assert.ok(await save.isDisabled())
  await group.selectOption('')
  await saveDraft()
  const restored = await publish(4,'移除分组设置')
  assert.ok(!Object.hasOwn(restored,'affinity'))
  assert.deepEqual(errors,[])
  console.log('PASS  UI stable rollout, candidate ACL, no side effects, consumer rotation, viewer, mobile and reset')
} finally {
  await browser?.close()
  if (gateway?.pid && gateway.exitCode===null && !gateway.signalCode) {
    const stopped = once(gateway,'exit')
    gateway.kill('SIGINT')
    await stopped
  }
  for (const server of origins) if (server.listening) await close(server)
  await rm(base,{recursive:true,force:true})
}
