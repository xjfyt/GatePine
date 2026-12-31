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
const mixed = 'Portal.Example.Test.', domain = 'portal.example.test', fixed = 'Origin.Example.Test:8443'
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
  let hits = 0
  const origin = await listen(({headers,url},res)=>{
    hits++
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
  const path = '/hello?q=1'
  // Send the literal field over a loopback connection to a non-default listener.
  async function probe(authority,status) {
    const response = await new Promise((accept,reject)=>{
      get({host,port,path,headers:{Host:authority},...deadline()},accept).on('error',reject)
    })
    assert.equal(response.statusCode,status,authority)
    let body = ''
    for await (const chunk of response.setEncoding('utf8')) body+=chunk
    return body
  }
  async function verifyOrigin(mode) {
    for (const [raw,legacy = raw] of [
      [mixed+':9443'], [mixed], [domain+':80',domain], [mixed+':80',mixed], [mixed+':00080',mixed],
      [domain+':443'], [mixed+':65535'],
    ]) {
      const expected = {node:host+':'+nodePort,preserve:legacy,requestAuthority:raw,requestName:domain,fixed}
      assert.deepEqual(JSON.parse(await probe(raw,200)),{host:expected[mode],forwarded:raw,url:path},mode+' '+raw)
    }
    if (mode==='requestAuthority') {
      const before = hits
      for (const invalid of [domain+':0',domain+':65536']) await probe(invalid,400)
      assert.equal(hits,before,'invalid authority reached the origin')
    }
  }
  function verifyConfig(config,mode) {
    const [value] = config.services
    assert.equal(value.id,service)
    assert.equal(value.preserveHost,mode==='preserve')
    const header = mode==='fixed'?{mode,value:fixed}:['requestName','requestAuthority'].includes(mode)?{mode}:undefined
    assert.deepEqual(value.hostHeader,header)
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
  const keepPort = dialog.getByRole('checkbox',{name:'保留显式默认端口',exact:true})
  const option = mode=>mode==='requestAuthority'?'preserve':mode
  const input = dialog.getByRole('textbox',{name:'指定 Host',exact:true})
  const save = button(dialog,'保存到草案')
  async function edit(mode) {
    await button(row,'编辑').click()
    assert.equal(await selector.inputValue(),option(mode))
    if (option(mode)==='preserve') assert.equal(await keepPort.isChecked(),mode==='requestAuthority')
    else assert.equal(await keepPort.count(),0)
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
      if (name.endsWith('preview')) {
        const host = target.locator('small')
        assert.ok(await host.evaluate(el=>el.scrollWidth<=el.clientWidth+1 &&
          el.scrollHeight<=el.clientHeight+1),'truncated host change at '+viewport.width)
      }
      if (shots) await page.screenshot({path:join(shots,'host-'+name+'-'+viewport.width+'.png'),animations:'disabled'})
    }
  }
  let previous = 'node', revision = 1
  const legacyHint = '客户端 Host（默认端口可能省略）'
  const exactHint = '客户端 Host（保留显式默认端口）'
  for (const [mode,hint] of [
    ['preserve',legacyHint], ['requestAuthority',exactHint], ['preserve',legacyHint],
    ['requestName','客户端主机名'], ['fixed',fixed], ['node','取消自定义回源 Host'],
  ]) {
    await edit(previous)
    await selector.selectOption(option(mode))
    if (option(mode)==='preserve') {
      if (previous==='node') assert.equal(await keepPort.isChecked(),false)
      await keepPort.setChecked(mode==='requestAuthority')
      await dialog.locator('.net-rail').getByText('回源 Host · '+hint,{exact:true}).waitFor()
      assert.match(await dialog.locator('#host-rule').innerText(),
        mode==='requestAuthority'?/未带端口时不补写/:/可能省略默认端口/)
      if (mode==='requestAuthority') await layout(keepPort.locator('..'),'request-authority')
    } else assert.equal(await keepPort.count(),0)
    if (mode==='fixed') {
      await input.fill('https://origin.example.org/path')
      await save.click()
      await dialog.getByRole('alert').filter({hasText:'指定 Host'}).waitFor()
      await input.fill(fixed)
    }
    if (mode==='fixed' || mode==='requestAuthority') {
      // Changing protocol temporarily must not destroy a pending HTTP edit.
      const protocol = dialog.getByRole('combobox',{name:'回源协议',exact:true})
      await protocol.selectOption('tcp')
      await selector.waitFor({state:'hidden'})
      assert.equal(await keepPort.count(),0)
      await protocol.selectOption('http')
      if (mode==='fixed') assert.equal(await input.inputValue(),fixed)
      else assert.equal(await keepPort.isChecked(),true)
      await dialog.locator('details.permissions summary').click()
      const grants = dialog.getByLabel('允许聚合读取的路径',{exact:true})
      await grants.fill('/catalog')
      if (mode==='requestAuthority') assert.equal(await keepPort.isDisabled(),true)
      await save.click()
      await dialog.getByRole('alert').filter({hasText:'回源 Host'}).waitFor()
      assert.equal(await selector.inputValue(),option(mode))
      await grants.fill('')
      if (mode==='fixed') await layout(input,'fixed')
      else assert.equal(await keepPort.isChecked(),true)
    } else {
      assert.equal(await input.count(),0)
      if (mode==='requestName') await layout(selector,'request-name')
    }
    await save.click()
    await dialog.waitFor({state:'hidden'})
    await edit(mode)
    // Re-saving an untouched draft must not upgrade or downgrade either spelling.
    await save.click()
    await dialog.waitFor({state:'hidden'})

    const response = page.waitForResponse('**/admin/v1/preview')
    await button(page,'预览发布').click()
    await dialog.getByText('预检通过',{exact:true}).waitFor()
    verifyConfig((await (await response).json()).config,mode)
    const item = dialog.locator('.item').filter({hasText:service})
    assert.ok((await item.locator('small').innerText()).includes(hint),'missing preview for '+mode)
    if (mode==='requestAuthority' || previous==='requestAuthority') {
      const before = mode==='requestAuthority'?legacyHint:exactHint
      assert.ok((await item.locator('small').innerText()).includes(before+' → 回源 Host · '+hint))
      if (mode==='requestAuthority') await layout(item,'authority-preview')
    }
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
  console.log('PASS  embedded Host editor, aggregate exclusion, draft, preview, five live Host modes, exact ports and mobile')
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
