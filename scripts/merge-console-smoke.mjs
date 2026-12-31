// Run only against a fresh disposable gateway and an isolated browser context.
import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { randomBytes } from 'node:crypto'
import { once } from 'node:events'
import { mkdtemp, readFile, rm } from 'node:fs/promises'
import { createServer } from 'node:net'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { setTimeout as sleep } from 'node:timers/promises'
import { chromium } from 'playwright-core'

const host = '127.0.0.1'
const dir = await mkdtemp(join(tmpdir(),'gatepine-merge-'))
const secret = ()=>randomBytes(24).toString('hex')
const owner = {username:'owner',password:secret(),bootstrapToken:secret()}
const editor = {username:'editor',password:secret(),role:'operator'}
const local = '192.0.2.0/24'
const errors = [], servers = []
let gateway, browser
const close = server=>new Promise(done=>server.close(done))
async function reserve() {
  const server = createServer()
  servers.push(server)
  server.listen(0,host)
  await once(server,'listening')
  return server
}

try {
  const control = await reserve(), incoming = await reserve()
  const address = host+':'+control.address().port
  const admin = 'http://'+address
  const listener = {id:'demo',protocol:'http',bind:host,port:incoming.address().port}
  const env = Object.fromEntries(Object.entries(process.env).filter(([name])=>!name.startsWith('GATEPINE_')))
  await close(control)
  gateway = spawn(resolve(process.argv[2] || 'target/debug/gatepine'),['--data-dir',dir,'--admin',address],{
    cwd:dir,env:{...env,GATEPINE_BOOTSTRAP_TOKEN:owner.bootstrapToken},stdio:'inherit',
  })
  await once(gateway,'spawn')
  for (let i=0;;i++) {
    assert.ok(i<120 && gateway.exitCode===null && !gateway.signalCode,'gateway unavailable')
    if ((await fetch(admin+'/healthz',{signal:AbortSignal.timeout(1000)}).catch(()=>null))?.ok) break
    await sleep(75)
  }
  let token
  async function api(path,body,method=body?'POST':'GET') {
    const res = await fetch(admin+'/admin/v1/'+path,{
      method,redirect:'error',signal:AbortSignal.timeout(10000),
      headers:{'Content-Type':'application/json',...(token && {Authorization:'Bearer '+token})},
      body:body && JSON.stringify(body),
    })
    assert.equal(res.status,200,path+' returned '+res.status)
    return res.json()
  }
  async function release(revision,limit,cidr) {
    const config = { listeners:[{...listener,maxConnections:limit,...(cidr && {trustedProxies:[cidr]})}] }
    assert.equal((await api('publish',{baseRevision:revision-1,config,reason:'另一个管理员更新配置'})).revision,revision)
  }
  token=(await api('bootstrap',owner)).token
  await api('users/'+editor.username,{role:editor.role,password:editor.password},'PUT')
  await close(incoming)
  await release(1,100)
  browser=await chromium.launch({executablePath:process.env.CHROMIUM_PATH || undefined})
  const desktop = {width:1440,height:950}
  const page = await browser.newPage({viewport:desktop,locale:'zh-CN'})
  page.setDefaultTimeout(15000)
  page.on('pageerror',e=>errors.push(e.name))
  page.on('dialog',d=>d.accept())
  const submitted = []
  page.on('response',response=>{
    if (response.url().endsWith('/admin/v1/publish')) submitted.push(response.status())
  })
  const dialog = page.locator('dialog[open]')
  const button = (name,root=page)=>root.getByRole('button',{name,exact:true})
  const apply = button('校验并合并',dialog)
  const mine = dialog.getByRole('button',{name:/采用草案/})
  const revision = n=>page.locator('.gp-revision').filter({hasText:'v'+n}).waitFor()
  const dismiss = async()=>{
    await button('取消',dialog).click()
    await dialog.waitFor({state:'hidden'})
  }
  async function checkDraft(n,max) {
    await revision(n)
    await button('配置文件').click()
    const cfg = JSON.parse(await dialog.getByLabel('配置 JSON').inputValue())
    assert.deepEqual(cfg.listeners[0].trustedProxies,[local])
    assert.equal(cfg.listeners[0].maxConnections,max)
    await dismiss()
    assert.equal((await api('config')).revision,n)
  }
  async function capture(name) {
    for (const [size,tag] of [[desktop,'desktop'],[{width:390,height:844},'mobile']]) {
      await page.setViewportSize(size)
      assert.ok(await dialog.evaluate(el=>el.scrollWidth<=el.clientWidth+1 && el.clientWidth<=innerWidth &&
        el.querySelector('section').scrollWidth<=el.querySelector('section').clientWidth+1))
      if (process.env.GATEPINE_SCREENSHOTS) await page.screenshot({
        path:join(process.env.GATEPINE_SCREENSHOTS,'merge-'+name+'-'+tag+'.png'),
      })
    }
    await page.setViewportSize(desktop)
  }
  async function upload(payload) {
    await button('配置文件').click()
    await dialog.getByLabel('载入恢复副本').setInputFiles({
      name:'recovery.json',mimeType:'application/json',buffer:Buffer.from(JSON.stringify(payload)),
    })
  }

  await page.goto(admin)
  await page.locator('input[name=username]').fill(editor.username)
  await page.locator('input[name=password]').fill(editor.password)
  await page.locator('form button[type=submit]').click()
  await page.locator('nav a[href="#listeners"]').click()
  await button('编辑',page.locator('tbody tr').filter({hasText:'demo'})).click()
  await dialog.getByLabel('可信代理 IP 或网段',{exact:true}).fill(local)
  await button('保存到草案',dialog).click()
  await button('配置文件').click()
  const save = page.waitForEvent('download')
  await button('导出恢复副本').click()
  const file = await save
  const recovery = JSON.parse(await readFile(await file.path(),'utf8'))
  await file.delete()
  assert.equal(recovery.revision,1)
  assert.equal(recovery.baseline.listeners[0].maxConnections,100)
  assert.deepEqual(recovery.content.listeners[0].trustedProxies,[local])
  assert.ok(!('token' in recovery))
  await dismiss()

  await release(2,200)
  await button('预览发布').click()
  await button('比较并合并',dialog).click()
  await dialog.getByText('没有未解决的冲突').waitFor()
  await apply.click()
  await checkDraft(2,200)
  assert.deepEqual(submitted,[])

  await button('预览发布').click()
  await dialog.getByText('预检通过',{exact:true}).waitFor()
  await release(3,300,'198.51.100.0/24')
  await dialog.getByLabel('发布说明').fill('旧草案')
  await button('确认发布',dialog).click()
  await button('比较并合并',dialog).click()
  await mine.waitFor()
  assert.ok(await apply.isDisabled())
  await capture('conflict')
  await mine.click()
  await release(4,400,'203.0.113.0/24')
  await apply.click()
  await dialog.getByText(/线上 v4/).waitFor()
  await mine.waitFor()
  assert.equal(await mine.getAttribute('aria-pressed'),'false')
  assert.ok(await apply.isDisabled())

  // Even a successful preview can already be stale by the time it returns.
  await mine.click()
  await page.route('**/admin/v1/preview',async route=>{
    const response = await route.fetch()
    await release(5,500,'203.0.113.0/24')
    await route.fulfill({response})
  },{times:1})
  await apply.click()
  await dialog.getByText(/线上 v5/).waitFor()
  await mine.waitFor()
  assert.ok(await apply.isDisabled())
  await mine.click()
  await apply.click()
  await checkDraft(5,500)
  assert.deepEqual(submitted,[409])

  await page.reload()
  await revision(5)
  assert.equal(await button('放弃草案').count(),0)
  await upload({...recovery,owner:'other'})
  await dialog.getByText(/来源、账号或角色不符/).waitFor()
  await dismiss()
  await upload({...recovery,baseline:{...recovery.baseline,listeners:[]}})
  await dialog.getByText(/原基线与实例中的配置不符/).waitFor()
  assert.ok(await apply.isDisabled())
  await dismiss()
  await upload(recovery)
  await mine.click()
  assert.ok(await apply.isDisabled())
  await dialog.getByRole('checkbox',{name:/已核实副本/}).check()
  await capture('restore')
  await apply.click()
  await dialog.waitFor({state:'hidden'})
  await checkDraft(5,500)
  assert.deepEqual(submitted,[409])
  await button('预览发布').click()
  await dialog.getByText('预检通过',{exact:true}).waitFor()
  await dialog.getByLabel('发布说明').fill('核对并合并来源设置')
  await button('确认发布',dialog).click()
  await revision(6)
  const live = await api('config')
  assert.deepEqual(live.config.listeners[0].trustedProxies,[local])
  assert.equal(live.config.listeners[0].maxConnections,500)
  assert.deepEqual(submitted,[409,200])
  assert.deepEqual(errors,[])
  console.log('PASS  three-way merge, stale preview and publish, third edit and post-preview drift, explicit recovery and responsive review')
} finally {
  await browser?.close()
  if (gateway?.pid && gateway.exitCode===null && !gateway.signalCode) {
    const stopped = once(gateway,'exit')
    gateway.kill('SIGINT')
    await stopped
  }
  for (const server of servers) if (server.listening) await close(server)
  await rm(dir,{recursive:true,force:true})
}
