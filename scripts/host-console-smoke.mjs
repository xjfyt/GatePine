// Use a disposable gateway, its embedded console and one loopback echo origin.
// Seed the baseline through the API. Every subsequent edit goes through Chromium.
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

const host = '127.0.0.1', service = 'portal-origin'
const raw = 'Portal.Example.Test.:9443', domain = 'portal.example.test', fixed = 'Origin.Example.Test:8443'
const secret = () => randomBytes(24).toString('hex')
const owner = {username:'owner',password:secret(),bootstrapToken:secret()}
const base = await mkdtemp(join(tmpdir(),'gatepine-host-ui-'))
const shots = process.env.GATEPINE_SCREENSHOTS, desktop = {width:1440,height:950}
const servers = [], errors = []
let gateway, browser, token
const deadline = () => ({signal:AbortSignal.timeout(12000)})
async function listen(handler) {
  const server = createServer(handler)
  servers.push(server)
  server.listen(0,host)
  await once(server,'listening',deadline())
  return server
}
const close = server => new Promise(done=>server.close(done))
const button = (root,name) => root.getByRole('button',{name,exact:true})

try {
  if (shots) await mkdir(shots,{recursive:true})
  const origin = await listen(({headers,url},res)=>{
    res.end(JSON.stringify({host:headers.host,forwarded:headers['x-forwarded-host'],url}))
  })
  const control = await listen(), site = await listen()
  const port = site.address().port, nodePort = origin.address().port
  const endpoint = host+':'+control.address().port, admin = 'http://'+endpoint
  const env = Object.fromEntries(Object.entries(process.env).filter(([k])=>!k.startsWith('GATEPINE_')))
  await close(control)
  gateway = spawn(resolve(process.argv[2] || 'target/debug/gatepine'),['--data-dir',base,'--admin',endpoint],{
    cwd:base,stdio:'ignore',env:{...env,GATEPINE_BOOTSTRAP_TOKEN:owner.bootstrapToken},
  })
  await once(gateway,'spawn',deadline())
  for (let i=0; ; i++) {
    assert.ok(i<120 && gateway.exitCode===null && !gateway.signalCode,'gateway unavailable')
    const health = await fetch(admin+'/healthz',{redirect:'error',signal:AbortSignal.timeout(1000)}).catch(()=>null)
    if (health?.ok) { await health.arrayBuffer(); break }
    await sleep(75)
  }
  async function api(path,body) {
    const response = await fetch(admin+'/admin/v1/'+path,{
      method:body?'POST':'GET',redirect:'error',...deadline(),
      headers:{'Content-Type':'application/json',...(token && {Authorization:'Bearer '+token})},
      body:body && JSON.stringify(body),
    })
    assert.equal(response.status,200,path+' returned '+response.status)
    return response.json()
  }
  token = (await api('bootstrap',owner)).token
  const config = {
    listeners:[{id:'web',bind:host,port,protocol:'http'}],
    services:[{id:service,protocol:'http',endpoints:[{host,port:nodePort}]}],
    routes:[{id:'portal',listenerId:'web',host:domain,action:'proxy',serviceId:service,pathPrefix:'/'}],
  }
  await close(site)
  await api('publish',{baseRevision:0,config,reason:'门户回源基线'})
  const expected = {node:host+':'+nodePort,preserve:raw,requestName:domain,fixed}
  // Use a real Host field while keeping the socket address on loopback.
  async function verifyOrigin(mode) {
    const path = '/hello?q=1'
    const response = await new Promise((accept,reject)=>{
      get({host,port,path,headers:{Host:raw},...deadline()},accept).on('error',reject)
    })
    assert.equal(response.statusCode,200)
    let body = ''
    for await (const chunk of response.setEncoding('utf8')) body+=chunk
    assert.deepEqual(JSON.parse(body),{host:expected[mode],forwarded:raw,url:path})
  }
  function verifyConfig(config,mode) {
    const [value] = config.services
    assert.equal(value.id,service)
    assert.equal(value.preserveHost,mode==='preserve')
    assert.deepEqual(value.hostHeader,mode==='fixed'?{mode,value:fixed}:mode==='requestName'?{mode}:undefined)
    assert.equal(value.aggregatePaths,undefined)
  }
  await verifyOrigin('node')

  browser = await chromium.launch({executablePath:process.env.CHROMIUM_PATH || undefined})
  const page = await browser.newPage({viewport:desktop,locale:'zh-CN'})
  page.setDefaultTimeout(12000)
  page.on('pageerror',e=>errors.push(e.name))
  page.on('response',r=>{
    if (r.url().startsWith(admin+'/admin/v1/') && r.status()>=400) errors.push('management HTTP '+r.status())
  })
  await page.goto(admin)
  await page.locator('input[name=username]').fill(owner.username)
  await page.locator('input[name=password]').fill(owner.password).catch(()=>{ throw Error('password field unavailable') })
  await page.locator('form button[type=submit]').click()
  await page.locator('nav a[href="#services"]').click()
  const row = page.locator('.net-table tbody tr').filter({has:button(page,service)})
  const dialog = page.locator('dialog[open]')
  const selector = dialog.getByRole('combobox',{name:'回源 Host',exact:true})
  const input = dialog.getByRole('textbox',{name:'指定 Host',exact:true})
  const save = button(dialog,'保存到草案')
  async function edit(mode) {
    await button(row,'编辑').click()
    assert.equal(await selector.inputValue(),mode)
    if (mode==='fixed') assert.equal(await input.inputValue(),fixed)
    else assert.equal(await input.count(),0)
  }
  async function layout(target,name) {
    for (const viewport of [{width:320,height:800},{width:375,height:812},desktop]) {
      await page.setViewportSize(viewport)
      await target.evaluate(el=>el.scrollIntoView({block:'center'}))
      assert.ok(await target.evaluate(el=>[document.documentElement,el.closest('dialog'),el].every(item=>
        item && item.clientWidth<=innerWidth && item.scrollWidth<=item.clientWidth+1)),
        name+' overflows at '+viewport.width)
      if (name==='preview') {
        const host = target.locator('small')
        assert.ok(await host.evaluate(el=>el.scrollWidth<=el.clientWidth+1 &&
          el.scrollHeight<=el.clientHeight+1),'truncated host change at '+viewport.width)
      }
      if (shots) await page.screenshot({path:join(shots,'host-'+name+'-'+viewport.width+'.png'),animations:'disabled'})
    }
  }
  let previous = 'node', revision = 1
  for (const [mode,hint] of [
    ['preserve','客户端原始值'], ['requestName','客户端主机名'], ['fixed',fixed], ['node','取消自定义回源 Host'],
  ]) {
    await edit(previous)
    await selector.selectOption(mode)
    if (mode==='fixed') {
      await input.fill('https://origin.example.org/path')
      await save.click()
      await dialog.getByRole('alert').filter({hasText:'指定 Host'}).waitFor()
      await input.fill(fixed)
      // Changing protocol temporarily must not destroy a pending HTTP edit.
      const protocol = dialog.getByRole('combobox',{name:'回源协议',exact:true})
      await protocol.selectOption('tcp')
      await selector.waitFor({state:'hidden'})
      await protocol.selectOption('http')
      assert.equal(await input.inputValue(),fixed)
      await dialog.locator('details.permissions summary').click()
      const grants = dialog.getByLabel('允许聚合读取的路径',{exact:true})
      await grants.fill('/catalog')
      await save.click()
      await dialog.getByRole('alert').filter({hasText:'回源 Host'}).waitFor()
      assert.equal(await selector.inputValue(),mode)
      await grants.fill('')
      await layout(input,'fixed')
    } else {
      assert.equal(await input.count(),0)
      if (mode==='requestName') await layout(selector,'request-name')
    }
    await save.click()
    await dialog.waitFor({state:'hidden'})
    await edit(mode)
    await page.keyboard.press('Escape')
    await dialog.waitFor({state:'hidden'})

    const response = page.waitForResponse('**/admin/v1/preview')
    await button(page,'预览发布').click()
    await dialog.getByText('预检通过',{exact:true}).waitFor()
    verifyConfig((await (await response).json()).config,mode)
    const item = dialog.locator('.item').filter({hasText:service})
    assert.ok((await item.locator('small').innerText()).includes(hint),'missing preview for '+mode)
    if (mode==='fixed') {
      assert.ok((await item.locator('small').innerText()).includes('客户端主机名 → 回源 Host · '+fixed))
      await layout(item,'preview')
    }
    if (mode==='node') assert.ok((await item.locator('small').innerText()).includes(fixed+' → 目标节点'))
    const before = await api('config')
    assert.equal(before.revision,revision)
    verifyConfig(before.config,previous)
    await verifyOrigin(previous)
    await dialog.getByLabel('发布说明').fill('门户切换回源 Host · '+hint)
    await button(dialog,'确认发布').click()
    await dialog.waitFor({state:'hidden'})
    const live = await api('config')
    assert.equal(live.revision,++revision)
    verifyConfig(live.config,mode)
    await verifyOrigin(mode)
    previous = mode
  }
  assert.deepEqual(errors,[])
  console.log('PASS  embedded Host editor, aggregate exclusion, draft, preview, four live Host modes, forwarding and mobile')
} finally {
  await browser?.close()
  if (gateway?.pid && gateway.exitCode===null && !gateway.signalCode) {
    const stopped = once(gateway,'exit')
    gateway.kill('SIGINT')
    const timer = setTimeout(()=>gateway.kill('SIGKILL'),5000)
    await stopped
    clearTimeout(timer)
  }
  for (const server of servers) if (server.listening) {
    server.closeAllConnections()
    await close(server)
  }
  await rm(base,{recursive:true,force:true})
}
