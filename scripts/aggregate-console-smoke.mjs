// Use a disposable gateway. Create users and verify snapshots via the API.
// Author, compare and publish all configuration through the embedded console.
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

const host = '127.0.0.1', domain = 'shop.example.org', route = 'shop-home'
const sources = [
  {name:'catalog', serviceId:'catalog-api', path:'/v1/catalog', required:true},
  {name:'notice', serviceId:'notice-api', path:'/current', required:false},
]
const secret = () => randomBytes(24).toString('hex')
const owner = {username:'owner',password:secret(),bootstrapToken:secret()}
const operator = {username:'editor',password:secret(),role:'operator'}
const viewer = {username:'reader',password:secret(),role:'viewer'}
const key = secret(), desktop = {width:1440,height:950}
const shots = process.env.GATEPINE_SCREENSHOTS
const base = await mkdtemp(join(tmpdir(),'gatepine-aggregate-ui-'))
const servers = [], errors = [], hits = [0,0], ports = []
let gateway, browser, token, broken
const deadline = () => ({signal:AbortSignal.timeout(12000)})
async function listen(handler) {
  const server = createServer(handler)
  servers.push(server)
  server.listen(0,host)
  await once(server,'listening',deadline())
  return server
}
const close = server => new Promise(done=>server.close(done))
const button = (scope,name) => scope.getByRole('button',{name,exact:true})
const row = (page,id) => page.locator('.net-table tbody tr').filter({has:button(page,id)})
const modal = page => page.locator('dialog[open]')
async function navigate(page,id) {
  const link = 'nav a[href="#'+id+'"]'
  await page.locator(link).click()
  await page.locator(link+'[aria-current=page]').waitFor()
}
async function dismiss(page) {
  await page.keyboard.press('Escape')
  await modal(page).waitFor({state:'hidden'})
}
async function layout(page,target,name) {
  await target.waitFor()
  for (const viewport of [{width:320,height:800},desktop]) {
    await page.setViewportSize(viewport)
    await target.evaluate(el=>el.scrollIntoView({block:'center'}))
    assert.ok(await target.evaluate(el=>[document.documentElement,el.closest('dialog'),el].every(item=>
      !item || (item.clientWidth<=innerWidth && item.scrollWidth<=item.clientWidth+1))),
      name+' overflows at '+viewport.width)
    if (shots) {
      assert.equal(await page.locator('input[type=password], textarea[aria-label="访问密钥"]').count(),0)
      await page.screenshot({path:join(shots,'aggregate-'+name+'-'+viewport.width+'.png'),animations:'disabled'})
    }
  }
}

try {
  if (shots) await mkdir(shots,{recursive:true})
  for (const [i,source] of sources.entries()) {
    const server = await listen((request,response)=>{
      hits[i]++
      const {headers,method,url} = request
      if (method!=='GET' || url!==source.path || headers.accept!=='application/json' ||
          headers['accept-encoding']!=='identity') errors.push('unexpected source request')
      if (['x-api-key','authorization','cookie','x-request-id','x-forwarded-for'].some(k=>k in headers))
        errors.push('forwarded client headers')
      response.writeHead(200,{'Content-Type':'application/json'})
      response.end(broken===source.name ? '{' : JSON.stringify({id:i+1}))
    })
    ports.push(server.address().port)
  }
  const control = await listen(), reserved = await listen()
  const port = reserved.address().port, endpoint = host+':'+control.address().port
  const admin = 'http://'+endpoint
  const env = Object.fromEntries(Object.entries(process.env).filter(([k])=>!k.startsWith('GATEPINE_')))
  await close(control)
  gateway = spawn(resolve(process.argv[2] || 'target/debug/gatepine'),['--data-dir',base,'--admin',endpoint],{
    cwd:base,stdio:'ignore',env:{...env,GATEPINE_BOOTSTRAP_TOKEN:owner.bootstrapToken,GATEPINE_KEY_SHOP_READ:key},
  })
  await once(gateway,'spawn')
  for (let i=0; ; i++) {
    assert.ok(i<120 && gateway.exitCode===null && !gateway.signalCode,'gateway unavailable')
    const health = await fetch(admin+'/healthz',{redirect:'error',signal:AbortSignal.timeout(1000)}).catch(()=>null)
    if (health?.ok) { await health.arrayBuffer(); break }
    await sleep(75)
  }
  async function api(path,body,method=body?'POST':'GET') {
    const response = await fetch(admin+'/admin/v1/'+path,{
      method,redirect:'error',...deadline(),
      headers:{'Content-Type':'application/json',...(token && {Authorization:'Bearer '+token})},
      body:body && JSON.stringify(body),
    })
    assert.equal(response.status,200,path+' returned '+response.status)
    return response.json()
  }
  token = (await api('bootstrap',owner)).token
  for (const {username,password,role} of [operator,viewer]) await api('users/'+username,{password,role},'PUT')
  browser = await chromium.launch({executablePath:process.env.CHROMIUM_PATH || undefined})
  async function login(user) {
    const page = await browser.newPage({viewport:desktop,locale:'zh-CN'})
    page.setDefaultTimeout(12000)
    page.on('pageerror',e=>errors.push(e.name))
    page.on('response',r=>{
      if (r.url().startsWith(admin+'/admin/v1/') && r.status()>=400) errors.push('management HTTP '+r.status())
    })
    await page.goto(admin)
    await page.locator('input[name=username]').fill(user.username)
    await page.locator('input[name=password]').fill(user.password).catch(()=>{ throw Error('password field unavailable') })
    await page.locator('form button[type=submit]').click()
    await page.locator('nav').waitFor()
    return page
  }

  const page = await login(operator), dialog = modal(page)
  const field = name => dialog.getByLabel(name,{exact:true})
  const save = button(dialog,'保存到草案')
  async function saveDraft() {
    await save.click()
    await dialog.waitFor({state:'hidden'})
  }
  await navigate(page,'listeners')
  await button(page,'新建监听器').click()
  await field('监听器标识').fill('web')
  await field('监听地址').fill(host)
  await field('端口').fill(String(port))
  await saveDraft()

  await navigate(page,'services')
  const grants = field('允许聚合读取的路径')
  const grantPanel = dialog.locator('details').filter({hasText:'聚合读取许可'})
  for (const [i,source] of sources.entries()) {
    await button(page,'新建服务').click()
    await field('服务标识').fill(source.serviceId)
    await field('主机 1').fill(host)
    await field('端口').fill(String(ports[i]))
    await grantPanel.locator('summary').click()
    await grants.fill(source.path)
    if (!source.required) {
      await dialog.locator('details.acl summary').click()
      await field('黑名单').fill('192.0.2.5')
      await layout(page,grantPanel,'permission')
    }
    await saveDraft()
  }
  await navigate(page,'routes')
  await button(page,'新建路由').click()
  await field('路由标识').fill(route)
  await field('域名').fill(domain)
  await button(dialog,'JSON 聚合').click()
  await field('精确路径').fill('/home')
  await field('生成请求 ID').check()
  const timeout = field('聚合总超时（毫秒）')
  assert.equal(await timeout.inputValue(),'1000')
  await timeout.fill('1500')
  for (const [i,source] of sources.entries()) {
    const prefix = '源 '+(i+1)+' '
    await field(prefix+'名称').fill(source.name)
    await field(prefix+'服务').selectOption(source.serviceId)
    await field(prefix+'路径').selectOption(source.path)
    assert.ok(await field(prefix+'必需').isChecked())
    if (!source.required) await field(prefix+'必需').uncheck()
  }
  await field('策略标识').fill('shop-read')
  await field('调用密钥环境变量名').fill('GATEPINE_KEY_SHOP_READ')
  await field('源 2 名称').fill('catalog')
  await save.click()
  await dialog.getByRole('alert').filter({hasText:'重复'}).waitFor()
  await field('源 2 名称').fill('notice')
  await field('源 2 名称').blur()
  await layout(page,dialog.locator('section[aria-label="聚合源"]'),'editor')
  await saveDraft()

  async function simulate(p,ip,access) {
    const box = modal(p)
    await box.getByLabel('直接连接 IP（选填）').fill(ip)
    const response = p.waitForResponse('**/admin/v1/simulate')
    await button(box,'开始试算').click()
    const plan = await (await response).json()
    assert.equal(plan.routeId,route)
    assert.equal(plan.action,'aggregate')
    assert.equal(plan.branches.length,1)
    assert.equal(plan.branches[0].outcome,({allow:'pass',deny:'deny',unknown:'unknown'})[access])
    assert.deepEqual(plan.aggregate,{timeoutMs:1500,sources:sources.map(s=>({...s,access:s.required?'allow':access}))})
    const result = box.locator('.sim-result')
    const list = result.locator('[aria-label="聚合来源"]')
    await list.waitFor()
    assert.match(await list.innerText(),/1500/)
    for (const [i,source] of plan.aggregate.sources.entries()) {
      const item = list.locator('li').nth(i)
      const label = {allow:'来源允许',deny:'来源拒绝',unknown:'来源未知'}[source.access]
      for (const value of [source.name,source.required?'必需':'可选',label])
        await item.getByText(value,{exact:true}).waitFor()
      const text = await item.innerText()
      assert.ok(text.includes(source.serviceId) && text.includes(source.path))
    }
    assert.doesNotMatch(await result.innerText(),/%/)
    if (access==='deny') await result.getByText(/403 拒绝/).waitFor()
    return list
  }
  await button(row(page,route),'试算').click()
  await simulate(page,'','unknown')
  const denied = await simulate(page,'192.0.2.5','deny')
  await layout(page,denied,'denied')
  await simulate(page,host,'allow')
  await button(dialog,'加入样例').click()
  await dismiss(page)
  async function publish(baseRevision,reason) {
    await button(page,'预览发布').click()
    await dialog.getByText('预检通过',{exact:true}).waitFor()
    const affected = dialog.locator('[aria-label="聚合路由影响"]')
    assert.ok((await affected.innerText()).includes(route))
    if (baseRevision===0) {
      await affected.getByText('查看来源与路径').click()
      await layout(page,affected,'preview')
    } else {
      assert.match(await affected.innerText(),/关联变更/)
      assert.match(await affected.innerText(),/notice-api.*IP 黑名单/)
    }
    await button(dialog,'对照全部').click()
    const pair = dialog.locator('.samples .pair')
    await pair.waitFor()
    assert.doesNotMatch(await pair.innerText(),/%/)
    const [before,after] = await pair.locator('.decision').allInnerTexts()
    assert.match(before,baseRevision===0 ? /未匹配路由/ : /静态检查通过/)
    assert.match(after,baseRevision===0 ? /静态检查通过/ : /403\s+拒绝/)
    assert.equal((await api('config')).revision,baseRevision)
    await field('发布说明').fill(reason)
    await button(dialog,'确认发布').click()
    await dialog.waitFor({state:'hidden'})
    const live = await api('config')
    assert.equal(live.revision,baseRevision+1)
    return live.config
  }
  await close(reserved)
  const live = await publish(0,'商店首页聚合目录与公告')
  const rule = live.routes[0]
  assert.equal(rule.action,'aggregate')
  assert.equal(rule.exactPath,true)
  assert.equal(rule.requestId,true)
  assert.deepEqual(rule.methods,['GET'])
  assert.deepEqual(rule.policyIds,['shop-read'])
  assert.deepEqual(rule.aggregate,{timeoutMs:1500,sources})
  assert.deepEqual(live.services.map(s=>s.aggregatePaths),sources.map(s=>[s.path]))

  // Connect to loopback even though the HTTP virtual host is a DNS name.
  async function request(status,data,failures) {
    const headers = {Host:domain,Cookie:'demo=1',...(status!==401 && {'X-API-Key':key})}
    const response = await new Promise((accept,reject)=>{
      get({host,port,path:'/home',headers,...deadline()},accept).on('error',reject)
    })
    assert.equal(response.statusCode,status)
    let body = ''
    for await (const chunk of response.setEncoding('utf8')) body+=chunk
    assert.ok(!body.includes(key),'business credential in response')
    if (!failures) return
    assert.equal(response.headers['cache-control'],'no-store')
    assert.match(response.headers['content-type'],/^application\/json\b/i)
    assert.deepEqual(JSON.parse(body),{complete:!Object.keys(failures).length,data,errors:failures})
    assert.ok(response.headers['x-request-id'])
    return response.headers['x-request-id']
  }
  await request(401)
  assert.deepEqual(hits,[0,0])
  await request(200,{catalog:{id:1},notice:{id:2}},{})
  broken = 'notice'
  const partialId = await request(200,{catalog:{id:1}},{notice:'invalid_json'})
  broken = 'catalog'
  await request(502,{},{catalog:'invalid_json'})
  assert.deepEqual(hits,[3,3])

  await navigate(page,'services')
  const used = row(page,'notice-api')
  await button(used,'移除').click()
  await dialog.getByText(/请先解除关联/).waitFor()
  assert.ok((await dialog.innerText()).includes(route))
  assert.equal(await button(dialog,'确认移除').count(),0)
  await button(dialog,'查看关联').click()
  await dialog.getByText(/关联路由/).waitFor()
  await dismiss(page)
  await button(used,'编辑').click()
  await grants.fill('')
  await save.click()
  await dialog.getByRole('alert').filter({hasText:route}).waitFor()
  // Only the optional service changes. Its ACL must still block the entire
  // parent before either source is contacted, both in comparison and live.
  await grants.fill('/current')
  await field('黑名单').fill(host)
  await saveDraft()
  const updated = await publish(1,'收紧公告服务来源范围')
  assert.deepEqual(updated.routes,live.routes)
  await request(403)
  assert.deepEqual(hits,[3,3])

  const reader = await login(viewer)
  const metrics = reader.locator('[aria-label="JSON 聚合"]')
  await metrics.locator('summary').filter({hasText:'子请求统计'}).click()
  for (const [name,value] of Object.entries({'名额占用':'0/16','完整':'1','部分':'1','失败':'1','取消':'0','成功':'4','JSON 无效':'2'})) {
    const cell = metrics.locator('dl > div').filter({has:reader.getByText(name,{exact:true})}).locator('dd')
    assert.equal((await cell.innerText()).replace(/\s/g,''),value,name)
  }
  await layout(reader,metrics,'metrics')
  await button(metrics,'查看部分成功的聚合请求').click()
  const logs = reader.locator('tbody tr').filter({hasText:route})
  await logs.getByText('聚合部分成功',{exact:true}).waitFor()
  assert.equal(await logs.count(),1)
  await button(logs,'诊断 200 '+partialId).click()
  const details = modal(reader)
  await details.getByText(/可选来源有缺失/).waitFor()
  await details.getByText(partialId,{exact:true}).waitFor()
  await layout(reader,details,'partial')
  await dismiss(reader)
  await button(reader,'清除筛选').click()
  for (const reason of ['聚合完整','聚合部分成功','聚合失败']) await logs.getByText(reason,{exact:true}).waitFor()
  await navigate(reader,'routes')
  const readRow = row(reader,route)
  await button(readRow,'查看详情').click()
  await details.locator('[aria-label="聚合来源"]').waitFor()
  assert.equal(await button(details,'编辑路由').count(),0)
  await dismiss(reader)
  for (const name of ['编辑','移除','新建路由','预览发布']) assert.equal(await button(reader,name).count(),0)
  await button(readRow,'试算').click()
  await layout(reader,await simulate(reader,'192.0.2.10','allow'),'viewer')
  await dismiss(reader)
  assert.equal((await api('config')).revision,2)
  assert.deepEqual(hits,[3,3])
  assert.deepEqual(errors,[])
  console.log('PASS  embedded aggregate editor, ACL and comparison, publish, JSON outcomes, metrics, viewer, protected references and mobile')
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
