// Exercise same-site redirects in a disposable instance. Never follow Location.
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
const base = await mkdtemp(join(tmpdir(),'gatepine-redirect-ui-'))
const secret = () => randomBytes(24).toString('hex')
const owner = { username:'owner', password:secret(), bootstrapToken:secret() }
const sockets = [], errors = []
const desktop = {width:1440,height:950}
const shots = process.env.GATEPINE_SCREENSHOTS
const timeout = () => ({signal:AbortSignal.timeout(12000)})
const close = server => new Promise(done=>server.close(done))
let gateway, browser, token

async function reserve() {
  const server = createServer()
  sockets.push(server)
  server.listen(0,host)
  await once(server,'listening',timeout())
  return server
}

try {
  const panel = await reserve(), site = await reserve()
  const endpoint = host+':'+panel.address().port
  const port = site.address().port
  const admin = 'http://'+endpoint
  const data = 'http://'+host+':'+port+'/api'
  const env = Object.fromEntries(Object.entries(process.env).filter(([key])=>!key.startsWith('GATEPINE_')))
  await close(panel)
  gateway = spawn(resolve(process.argv[2] || 'target/debug/gatepine'),['--data-dir',base,'--admin',endpoint],{
    cwd:base,stdio:'ignore',env:{...env,GATEPINE_BOOTSTRAP_TOKEN:owner.bootstrapToken},
  })
  await once(gateway,'spawn',timeout())
  for (let n=0; ; n++) {
    assert.ok(n<120 && gateway.exitCode===null && !gateway.signalCode,'gateway unavailable')
    const health = await fetch(admin+'/healthz',{redirect:'error',signal:AbortSignal.timeout(1000)}).catch(()=>null)
    if (health?.ok) { await health.arrayBuffer(); break }
    await sleep(75)
  }
  async function api(path,body) {
    const reply = await fetch(admin+'/admin/v1/'+path,{
      method:body?'POST':'GET', redirect:'error', ...timeout(),
      headers:{'Content-Type':'application/json',...(token && {Authorization:'Bearer '+token})},
      body:body && JSON.stringify(body),
    })
    assert.equal(reply.status,200,path+' returned '+reply.status)
    return reply.json()
  }
  async function location(query,expected) {
    const reply = await fetch(data+query,{redirect:'manual',...timeout()})
    await reply.arrayBuffer()
    assert.equal(reply.status,301)
    assert.equal(reply.headers.get('location'),expected)
  }
  const config = {
    listeners:[{id:'web',bind:host,port,protocol:'http'}],
    routes:[{id:'slash',listenerId:'web',host,pathPrefix:'/api',exactPath:true,
      action:'redirect',redirect:'/api/',redirectCode:301}],
    policies:[{id:'replace-target',responseHeaders:{LoCaTiOn:'/other'}}],
  }
  token = (await api('bootstrap',owner)).token
  await close(site)
  await api('publish',{baseRevision:0,config,reason:'固定目标基线'})
  const raw = '?tag=a+b&tag=%2f&empty='
  await location(raw,'/api/')

  browser = await chromium.launch({executablePath:process.env.CHROMIUM_PATH || undefined})
  const page = await browser.newPage({viewport:desktop,locale:'zh-CN'})
  page.setDefaultTimeout(12000)
  page.on('pageerror',err=>errors.push(err.name))
  page.on('dialog',prompt=>prompt.accept())
  await page.goto(admin)
  await page.locator('input[name=username]').fill(owner.username)
  await page.locator('input[name=password]').fill(owner.password)
  await page.locator('form button[type=submit]').click()
  await page.locator('nav a[href="#routes"]').click()
  const row = page.locator('tbody tr').filter({hasText:'slash'})
  const dialog = page.locator('dialog[open]')
  const button = (name,root=dialog)=>root.getByRole('button',{name,exact:true})
  const edit = ()=>button('编辑',row).click()
  const field = dialog.getByLabel('重定向地址',{exact:true})
  const keep = dialog.getByRole('checkbox',{name:'保留原查询参数',exact:true})
  const conflict = dialog.getByRole('checkbox',{name:'replace-target'})
  const save = button('保存到草案')
  async function capture(name, target) {
    for (const viewport of [{width:320,height:780},desktop]) {
      await page.setViewportSize(viewport)
      await target.evaluate(el=>el.scrollIntoView({block:'center'}))
      for (const box of [target,dialog]) assert.ok(await box.evaluate(el=>
        el.scrollWidth<=el.clientWidth+1 && el.clientWidth<=innerWidth),name+' overflow at '+viewport.width)
      if (shots) {
        await mkdir(shots,{recursive:true})
        await page.screenshot({path:join(shots,'redirect-'+name+'-'+viewport.width+'.png'),animations:'disabled'})
      }
    }
  }
  async function publish(mode,revision) {
    await button('预览发布',page).click()
    await dialog.getByText('预检通过',{exact:true}).waitFor()
    await dialog.locator('.item small').filter({hasText:mode}).waitFor()
    await dialog.getByLabel('发布说明').fill('重定向 · '+mode)
    await button('确认发布').click()
    await dialog.waitFor({state:'hidden'})
    const live = await api('config')
    assert.equal(live.revision,revision)
    return live.config.routes[0]
  }

  await edit()
  assert.equal(await field.inputValue(),'/api/')
  assert.ok(!await keep.isChecked())
  await keep.check()
  for (const invalid of ['/api/?page=1','/api/#top','//example.test','https://example.test/docs']) {
    await field.fill(invalid)
    assert.ok(await keep.isChecked() && await keep.isEnabled())
    assert.ok(await save.isDisabled())
    assert.match(await dialog.locator('#redirect-hint').innerText(),/取消勾选/)
  }
  await keep.uncheck()
  assert.ok(await keep.isDisabled() && await save.isEnabled())
  await field.fill('/api/')
  await keep.check()
  await conflict.check()
  await dialog.locator('.net-error').filter({hasText:'Location'}).waitFor()
  assert.ok(await save.isDisabled())
  await conflict.uncheck()
  await button('静态文件').click()
  await button('重定向').click()
  assert.ok(!await keep.isChecked())
  await keep.check()
  await capture('editor',dialog.locator('.query-mode'))
  await save.click()
  await dialog.waitFor({state:'hidden'})
  await row.getByText(/保留原查询参数/).waitFor()
  await location(raw,'/api/')

  await button('试算',row).click()
  await dialog.getByLabel('路径',{exact:true}).fill('/api?lang=synthetic-marker')
  await button('开始试算').click()
  const single = dialog.locator('.sim-result')
  await single.getByText('保留原查询参数',{exact:true}).waitFor()
  assert.doesNotMatch(await single.innerText(),/synthetic-marker/)
  await button('加入样例').click()
  await button('对照全部').click()
  const comparison = dialog.locator('.samples .detail')
  await comparison.getByText('固定目标',{exact:true}).waitFor()
  await comparison.getByText('保留原查询参数',{exact:true}).waitFor()
  assert.doesNotMatch(await comparison.innerText(),/synthetic-marker/)
  await capture('comparison',comparison)
  await button('关闭',dialog.locator('form')).click()
  await dialog.waitFor({state:'hidden'})
  const opted = await publish('保留原查询参数',2)
  assert.equal(opted.redirectKeepQuery,true)
  await location(raw,'/api/'+raw)
  await location('','/api/')

  await edit()
  assert.ok(await keep.isChecked())
  await field.fill('/api/?source=fixed#guide')
  assert.ok(await save.isDisabled())
  await keep.uncheck()
  await save.click()
  await dialog.waitFor({state:'hidden'})
  const cleared = await publish('固定目标',3)
  assert.ok(!Object.hasOwn(cleared,'redirectKeepQuery'))
  await location(raw,'/api/?source=fixed#guide')
  assert.deepEqual(errors,[])
  console.log('PASS  same-site query opt-in, policy conflict, hidden samples, mobile, publish and clear')
} finally {
  await browser?.close()
  if (gateway?.pid && gateway.exitCode===null && !gateway.signalCode) {
    const stopped = once(gateway,'exit')
    gateway.kill('SIGINT')
    const timer = setTimeout(()=>gateway.kill('SIGKILL'),5000)
    await stopped
    clearTimeout(timer)
  }
  for (const server of sockets) if (server.listening) await close(server)
  await rm(base,{recursive:true,force:true})
}
