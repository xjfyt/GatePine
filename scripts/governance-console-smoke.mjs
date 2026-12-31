// Edit a disposable gateway in Chromium. The only traffic outside the console
// is loopback HTTP to the test listener and the origin created below.
import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { randomBytes } from 'node:crypto'
import { once } from 'node:events'
import { mkdtemp, rm } from 'node:fs/promises'
import { createServer } from 'node:http'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { setTimeout as sleep } from 'node:timers/promises'
import { chromium } from 'playwright-core'

const host = '127.0.0.1'
const source = '203.0.113.9'
const trusted = [host, '192.0.2.0/24']
const secret = () => randomBytes(24).toString('hex')
const user = { username:'operator', password:secret(), bootstrapToken:secret() }
const keys = { GATEPINE_KEY_FIRST:secret(), GATEPINE_KEY_SECOND:secret() }
const base = await mkdtemp(join(tmpdir(), 'gatepine-governance-ui-'))
const servers = []
const errors = []
const hits = []
let gateway, browser, held

async function listen(server) {
  servers.push(server)
  server.listen(0, host)
  await once(server, 'listening')
  return server.address().port
}
const close = server => new Promise(done => server.close(done))
const call = (url, options) => fetch(url, { redirect:'error', signal:AbortSignal.timeout(10000), ...options })
function origin(req, res) {
  hits.push({
    path:req.url, id:req.headers['x-request-id'], client:req.headers['x-real-ip'],
    forwarded:req.headers['x-forwarded-for'], hasKey:'x-api-key' in req.headers,
  })
  res.setHeader('X-Request-ID', 'origin-local')
  if (req.url === '/hold') {
    held = res
    res.write('started')
  } else {
    res.writeHead(503).end('maintenance')
  }
}

try {
  const port = await listen(createServer(origin))
  const listener = createServer(), adminSocket = createServer()
  const site = await listen(listener)
  const endpoint = host + ':' + await listen(adminSocket)
  const admin = 'http://' + endpoint
  const data = 'http://' + host + ':' + site
  const env = Object.fromEntries(Object.entries(process.env).filter(([name]) => !name.startsWith('GATEPINE_')))
  await close(adminSocket)
  gateway = spawn(resolve(process.argv[2] || 'target/debug/gatepine'), ['--data-dir', base, '--admin', endpoint], {
    cwd:base, env:{ ...env, ...keys, GATEPINE_BOOTSTRAP_TOKEN:user.bootstrapToken }, stdio:'inherit',
  })
  await once(gateway, 'spawn')
  for (let attempt = 0; ; attempt++) {
    if (gateway.exitCode !== null || gateway.signalCode) throw Error('gateway exited during startup')
    if ((await call(admin + '/healthz').catch(() => null))?.ok) break
    assert.ok(attempt < 120, 'gateway did not become ready')
    await sleep(75)
  }
  let token
  async function api(path, body) {
    const res = await call(admin + '/admin/v1/' + path, {
      method:body ? 'POST' : 'GET',
      headers:{ 'Content-Type':'application/json', ...(token && { Authorization:'Bearer ' + token }) },
      body:body && JSON.stringify(body),
    })
    assert.equal(res.status, 200, path + ' returned ' + res.status)
    return res.json()
  }
  assert.ok((await api('status')).requiresBootstrapToken)
  token = (await api('bootstrap', user)).token
  const config = {
    listeners:[{ id:'ingress', protocol:'http', bind:host, port:site }],
    services:[{ id:'ledger', protocol:'http', endpoints:[{ host, port, weight:1 }], allowIps:[source] }],
    routes:[{ id:'orders', host, pathPrefix:'/', listenerId:'ingress', serviceId:'ledger',
      action:'proxy', policyIds:['clients'] }],
    policies:[{ id:'clients', allowIps:[source] }], certificates:[],
  }
  await close(listener)
  assert.equal((await api('publish', { baseRevision:0, config, reason:'隔离入口与回环上游' })).revision, 1)

  browser = await chromium.launch({ executablePath:process.env.CHROMIUM_PATH || undefined })
  const desktop = { width:1440, height:950 }
  const page = await browser.newPage({ viewport:desktop, locale:'zh-CN' })
  page.setDefaultTimeout(10000)
  page.on('pageerror', err => errors.push(err.name))
  page.on('response', res => {
    if (res.status() >= 400) errors.push(res.status() + ' ' + new URL(res.url()).pathname)
  })
  const dialog = page.locator('dialog[open]')
  const field = name => dialog.getByLabel(name, { exact:true })
  const button = (name, scope = page) => scope.getByRole('button', { name, exact:true })
  async function narrow(scope) {
    await page.setViewportSize({ width:390, height:844 })
    await scope.scrollIntoViewIfNeeded()
    assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth),
      'mobile page exceeds the viewport')
    assert.ok(await scope.evaluate(el => el.scrollWidth <= el.clientWidth + 1),
      'mobile panel exceeds its container')
    await page.setViewportSize(desktop)
  }
  async function navigate(id) {
    const link = 'nav a[href="#' + id + '"]'
    await page.locator(link).click()
    await page.locator(link + '[aria-current=page]').waitFor()
  }
  async function edit(section, id, fill) {
    await navigate(section)
    await button('编辑', page.locator('tbody tr').filter({ hasText:id })).click()
    await fill()
    await narrow(dialog)
    await button('保存到草案', dialog).click()
    await dialog.waitFor({ state:'hidden' })
  }
  await page.goto(admin)
  await page.locator('input[name=username]').fill(user.username)
  await page.locator('input[name=password]').fill(user.password)
  await page.locator('form button[type=submit]').click()
  await edit('listeners', 'ingress', () => field('可信代理 IP 或网段').fill(trusted.join('\n')))
  await edit('services', 'ledger', async () => {
    await field('服务并发上限').fill('1')
    await field('响应体空闲超时（毫秒）').fill('15000')
  })
  await edit('routes', 'orders', () => field('生成请求 ID').check())
  await edit('policies', 'clients', async () => {
    await button('业务调用方', dialog).click()
    await button('添加调用方', dialog).click()
    await field('调用方标识').fill('billing')
    await field('调用方备注').fill('账单查询')
    await field('密钥环境变量名').fill(Object.keys(keys).join('\n'))
    await field('每分钟请求数').fill('3')
  })
  async function publish(revision, reason, sourceChanged) {
    await button('预览发布').click()
    await dialog.getByText('预检通过', { exact:true }).waitFor()
    assert.equal((await dialog.innerText()).includes('来源判定将变化'), sourceChanged)
    await dialog.getByLabel('发布说明').fill(reason)
    const published = page.waitForResponse(res => res.url().endsWith('/publish'))
    await button('确认发布', dialog).click()
    assert.equal((await published).status(), 200)
    await dialog.waitFor({ state:'hidden' })
    const live = await api('config')
    assert.equal(live.revision, revision)
    return live
  }
  const live = await publish(2, '可信来源、调用方与服务并发保护', true)
  assert.deepEqual(live.config.listeners[0].trustedProxies, trusted)
  const service = live.config.services[0]
  assert.deepEqual([service.maxInFlight, service.responseIdleMs], [1, 15000])
  assert.equal(live.config.routes[0].requestId, true)
  const [client] = live.config.policies[0].consumers
  assert.deepEqual([client.id, client.note, client.keyEnvs, client.rpm], ['billing', '账单查询', Object.keys(keys), 3])

  // Both keys share one caller window. Keep the first body open to distinguish
  // a local concurrency denial from the identical status produced by the origin.
  const ids = new Set()
  async function request(path, key, status) {
    const res = await call(data + path, { headers:{
      'X-Forwarded-For':source + ', 192.0.2.7', 'X-Request-ID':'client-local',
      ...(key && { 'X-API-Key':key }),
    } })
    assert.equal(res.status, status, path)
    const id = res.headers.get('x-request-id')
    assert.match(id, /^[a-f0-9]{8}-(?:[a-f0-9]{4}-){3}[a-f0-9]{12}$/i)
    assert.ok(!ids.has(id), 'request IDs must be unique')
    ids.add(id)
    if (path !== '/hold') {
      const text = await res.text()
      if (path === '/maintenance') assert.equal(text, 'maintenance')
    }
    return { id, res }
  }
  await request('/anonymous', null, 401)
  const first = await request('/hold', keys.GATEPINE_KEY_FIRST, 200)
  const busy = await request('/busy', keys.GATEPINE_KEY_SECOND, 503)
  assert.equal((await api('metrics')).serviceLimits[0].inFlight, 1)
  held.end('-done')
  assert.equal(await first.res.text(), 'started-done')
  const maintenance = await request('/maintenance', keys.GATEPINE_KEY_SECOND, 503)
  await request('/quota', keys.GATEPINE_KEY_FIRST, 429)
  assert.deepEqual(hits, [
    { path:'/hold', id:first.id, client:source, forwarded:source, hasKey:false },
    { path:'/maintenance', id:maintenance.id, client:source, forwarded:source, hasKey:false },
  ])
  const metrics = await api('metrics')
  const [limits] = metrics.serviceLimits, [caller] = metrics.consumers
  assert.deepEqual([limits.service, limits.inFlight, limits.rejected], ['ledger', 0, 1])
  assert.deepEqual([caller.consumer, caller.windowRequests, caller.rejected], ['billing', 3, 1])
  for (const value of Object.values(keys)) assert.ok(!JSON.stringify([live, metrics]).includes(value))
  const byId = id => metrics.logs.find(row => row.requestId === id)
  assert.equal(byId(busy.id)?.reason, 'service_busy')
  assert.equal(byId(maintenance.id)?.reason, 'upstream')

  await navigate('overview')
  await button('刷新指标').click()
  const protection = page.getByRole('region', { name:'流量保护' })
  const denied = button('查看 ledger 的并发拒绝日志', protection)
  await denied.waitFor()
  assert.equal(await denied.innerText(), '1')
  await button('调用方额度', protection).click()
  await protection.getByText('billing', { exact:true }).waitFor()
  assert.match(await protection.getByRole('table').innerText(), /3\s*\/\s*3/)
  await narrow(protection)
  await button('服务并发', protection).click()
  await denied.click()
  const logs = page.getByRole('region', { name:'访问记录' })
  const rows = logs.locator('tbody tr')
  const reason = logs.getByLabel('按处理原因筛选')
  await button('复制请求 ID ' + busy.id, logs).waitFor()
  assert.equal(await reason.inputValue(), 'service_busy')
  assert.equal(await logs.getByLabel('按命中服务筛选').inputValue(), 'ledger')
  assert.equal(await rows.count(), 1)
  assert.match(await rows.innerText(), /503/)
  await button('服务并发已满', rows).waitFor()
  await reason.selectOption('upstream')
  await logs.getByLabel('搜索访问日志').fill(maintenance.id)
  await button('复制请求 ID ' + maintenance.id, logs).waitFor()
  assert.equal(await rows.count(), 1)
  assert.match(await rows.innerText(), /503/)
  await button('上游响应', rows).waitFor()
  await narrow(logs)

  // Rotating a key without renaming its owner must preserve the live quota.
  await edit('policies', 'clients', async () => {
    await button('业务调用方', dialog).click()
    assert.equal(await field('调用方标识').inputValue(), 'billing')
    assert.equal(await field('密钥环境变量名').inputValue(), Object.keys(keys).join('\n'))
    await field('密钥环境变量名').fill('GATEPINE_KEY_SECOND')
  })
  const rotated = await publish(3, '结束双凭据过渡期', false)
  assert.deepEqual(rotated.config.policies[0].consumers[0].keyEnvs, ['GATEPINE_KEY_SECOND'])
  await request('/retired', keys.GATEPINE_KEY_FIRST, 401)
  await request('/retained', keys.GATEPINE_KEY_SECOND, 429)
  assert.equal(hits.length, 2)
  assert.deepEqual(errors, [])
  console.log('PASS  UI trusted proxy, rotating caller keys, concurrent requests, quotas, ID and 503 diagnostics')
} finally {
  if (held && !held.writableEnded) held.end()
  await browser?.close()
  if (gateway?.pid && gateway.exitCode === null && !gateway.signalCode) {
    const stopped = once(gateway, 'exit')
    gateway.kill('SIGINT')
    await stopped
  }
  for (const server of servers) if (server.listening) await close(server)
  await rm(base, { recursive:true, force:true })
}
