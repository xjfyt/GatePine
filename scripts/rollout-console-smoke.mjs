// Run against an embedded console with local origins, a disposable data directory
// and a fresh browser profile. Never sign in to an existing gateway.
import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { randomBytes } from 'node:crypto'
import { once } from 'node:events'
import { mkdtemp, readFile, rm } from 'node:fs/promises'
import { createServer } from 'node:http'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { setTimeout as sleep } from 'node:timers/promises'
import { chromium } from 'playwright-core'

const host = '127.0.0.1'
const secret = () => randomBytes(24).toString('hex')
const user = { username:'operator', password:secret() }
const consumer = secret(), setup = secret()
const base = await mkdtemp(join(tmpdir(), 'gatepine-rollout-ui-'))
const errors = []
const origins = []
const hits = []
let gateway, browser

async function listen(server) {
  origins.push(server)
  server.listen(0, host)
  await once(server, 'listening')
  return server.address().port
}
function upstream(name) {
  return createServer(async (request, response) => {
    try {
      const { url, headers } = request
      hits.push([name, url])
      response.setHeader('Content-Type', 'application/json')
      if (url === '/v1/responses') {
        let data = ''
        for await (const part of request) data += part
        const input = JSON.parse(data)
        assert.equal(input.model, 'demo-chat-v1')
        assert.equal(input.store, false)
        assert.ok(!headers.authorization && !headers['x-api-key'])
        return response.end(JSON.stringify({
          object:'response', id:'resp_test', model:input.model, status:'completed',
          output:[{ type:'message', role:'assistant', content:[{ type:'output_text', text:'ready' }] }],
          usage:{ input_tokens:5, output_tokens:2, total_tokens:7 },
        }))
      }
      response.setHeader('X-Internal', ['one', 'two'])
      response.end(JSON.stringify({ name, url, debug:headers['x-debug'] ?? null, retained:headers['x-keep'] }))
    } catch {
      errors.push('unexpected local upstream request')
      response.writeHead(500).end()
    }
  })
}
const close = server => new Promise(done => server.close(done))
const call = (url, options = {}) => fetch(url, {
  redirect:'error', signal:AbortSignal.timeout(10000), ...options,
})

try {
  const stable = await listen(upstream('stable'))
  const trial = await listen(upstream('trial'))
  const dataSocket = createServer(), adminSocket = createServer()
  const site = await listen(dataSocket)
  const endpoint = host + ':' + await listen(adminSocket)
  const admin = 'http://' + endpoint
  const data = 'http://' + host + ':' + site
  const env = Object.fromEntries(Object.entries(process.env).filter(([name]) => !name.startsWith('GATEPINE_')))
  await close(adminSocket)
  gateway = spawn(resolve(process.argv[2] || 'target/debug/gatepine'), ['--data-dir', base, '--admin', endpoint], {
    cwd:base, env:{ ...env, GATEPINE_KEY_DEMO:consumer, GATEPINE_BOOTSTRAP_TOKEN:setup }, stdio:'inherit',
  })
  await once(gateway, 'spawn')
  let ready = false
  for (let i = 0; i < 120; i++) {
    if (gateway.exitCode !== null || gateway.signalCode) throw Error('gateway exited during startup')
    if ((await call(admin + '/healthz').catch(() => null))?.ok) {
      ready = true
      break
    }
    await sleep(75)
  }
  assert.ok(ready, 'gateway did not become ready')
  let token
  async function api(path, body) {
    const reply = await call(admin + '/admin/v1/' + path, {
      method:body ? 'POST' : 'GET',
      headers:{ 'Content-Type':'application/json', ...(token && { Authorization:'Bearer ' + token }) },
      body:body && JSON.stringify(body),
    })
    assert.equal(reply.status, 200, path + ' returned ' + reply.status)
    return reply.json()
  }
  assert.ok((await api('status')).requiresBootstrapToken)
  token = (await api('bootstrap', { ...user, bootstrapToken:setup })).token
  const config = JSON.parse(await readFile(new URL('../examples/ai-loopback.json', import.meta.url)))
  config.listeners[0].port = site
  config.services[0].endpoints[0].port = stable
  config.services.push({ id:'trial', protocol:'http', endpoints:[{ host, port:trial }] })
  config.policies.push({ id:'clean', allowIps:[host] })
  config.routes.push({
    id:'fallback', action:'proxy', host, pathPrefix:'/orders',
    serviceId:'demo-origin', listenerId:config.listeners[0].id,
  })
  await close(dataSocket)
  assert.equal((await api('publish', { baseRevision:0, config, reason:'回环服务与前缀路由' })).revision, 1)

  browser = await chromium.launch({ executablePath:process.env.CHROMIUM_PATH || undefined })
  const page = await browser.newPage({ viewport:{ width:1440, height:950 }, locale:'zh-CN' })
  page.setDefaultTimeout(10000)
  page.on('pageerror', err => errors.push(err.name))
  page.on('response', r => { if (r.status() >= 400) errors.push(r.status() + ' ' + new URL(r.url()).pathname) })
  const dialog = page.locator('dialog[open]')
  const button = (name, scope = page) => scope.getByRole('button', { name, exact:true })
  const field = name => dialog.getByLabel(name, { exact:true })
  const row = text => page.locator('tbody tr').filter({ hasText:text })
  const navigate = async id => {
    const link = 'nav a[href="#' + id + '"]'
    await page.locator(link).click()
    await page.locator(link + '[aria-current=page]').waitFor()
  }
  const save = async () => {
    await button('保存到草案', dialog).click()
    await dialog.waitFor({ state:'hidden' })
  }
  const publish = async (revision, reason) => {
    await button('预览发布').click()
    await dialog.getByText('预检通过', { exact:true }).waitFor()
    await dialog.getByLabel('发布说明').fill(reason)
    const result = page.waitForResponse(r => r.url().endsWith('/publish'))
    await button('确认发布', dialog).click()
    assert.equal((await result).status(), 200)
    await dialog.waitFor({ state:'hidden' })
    const live = await api('config')
    assert.equal(live.revision, revision)
    return live.config
  }
  async function request(path, service, clean) {
    const res = await call(data + path, { headers:{ 'X-Debug':'client', 'X-Keep':'visible' } })
    assert.equal(res.status, 200)
    assert.equal(res.headers.has('x-internal'), !clean)
    assert.deepEqual(await res.json(), { name:service, url:path, debug:clean ? null : 'client', retained:'visible' })
  }
  await page.goto(admin)
  await page.locator('input[name=username]').fill(user.username)
  await page.locator('input[name=password]').fill(user.password)
  await page.locator('form button[type=submit]').click()
  await navigate('policies')
  await button('编辑', row('clean')).click()
  await field('策略备注').fill('移除内部调试标记')
  await button('头改写', dialog).click()
  await button('删除请求头', dialog).click()
  await field('请求头名称 1').fill('X-Debug')
  await button('删除响应头', dialog).click()
  await field('响应头名称 1').fill('X-Internal')
  await save()
  await page.getByPlaceholder('搜索策略、备注、头名称或路由').fill('调试标记')
  assert.equal(await row('clean').count(), 1)
  assert.equal(await row('demo-auth').count(), 0)

  await navigate('routes')
  await button('新建路由').click()
  await field('路由标识').fill('checkout')
  await field('域名').fill(host)
  await button('精确路径', dialog).click()
  await dialog.getByPlaceholder('/api', { exact:true }).fill('/orders')
  await dialog.getByRole('combobox', { name:'上游服务' }).selectOption('demo-origin')
  await dialog.getByRole('checkbox', { name:'启用灰度分流' }).check()
  await dialog.getByRole('combobox', { name:'灰度服务' }).selectOption('trial')
  await field('灰度比例（%）').fill('100')
  await dialog.getByRole('checkbox', { name:/clean/ }).check()
  await dialog.locator('.net-split').getByText('trial', { exact:true }).waitFor()
  await save()
  await button('试算', row('checkout')).click()
  const simulate = async path => {
    await field('路径').fill(path)
    const response = page.waitForResponse(r => r.url().endsWith('/simulate'))
    await button('开始试算', dialog).click()
    return (await response).json()
  }
  const plan = await simulate('/orders?item=4')
  assert.deepEqual([plan.routeId, plan.target, plan.canaryServiceId, plan.canaryPercent],
    ['checkout', 'demo-origin', 'trial', 100])
  await dialog.locator('.sim-result').getByText('匹配路由 checkout').waitFor()
  const result = await dialog.locator('.sim-result').innerText()
  for (const text of ['精确路径', 'demo-origin', 'trial', '100%']) assert.ok(result.includes(text), text)
  assert.equal((await simulate('/orders/42')).routeId, 'fallback')
  await dialog.locator('.sim-result').getByText('匹配路由 fallback').waitFor()
  await button('关闭', dialog.locator('form')).click()
  assert.deepEqual(hits, [], 'simulation must not visit an upstream')
  await request('/orders', 'stable', false)

  await navigate('ai')
  await button('编辑部署', row('demo-chat')).click()
  await field('任务类型').selectOption('responses')
  await dialog.locator('summary').click()
  await field('每分钟 Token 上限').fill('7')
  await save()
  const live = await publish(2, '订单精确路径切换与模型额度')
  const rule = live.routes.find(r => r.id === 'checkout')
  assert.deepEqual([rule.exactPath, rule.canaryServiceId, rule.canaryPercent], [true, 'trial', 100])
  const policy = live.policies.find(p => p.id === 'clean')
  assert.equal(policy.note, '移除内部调试标记')
  assert.deepEqual(policy.removeRequestHeaders.map(s => s.toLowerCase()), ['x-debug'])
  assert.deepEqual(policy.removeResponseHeaders.map(s => s.toLowerCase()), ['x-internal'])
  assert.deepEqual([live.aiTargets[0].task, live.aiTargets[0].tpm], ['responses', 7])
  await request('/orders?item=4', 'trial', true)
  await request('/orders/42', 'stable', false)
  const inference = () => call(data + '/ai/v1/responses', {
    method:'POST', headers:{ 'Content-Type':'application/json', Authorization:'Bearer ' + consumer },
    body:JSON.stringify({ model:'chat', input:'hello' }),
  })
  const response = await inference()
  assert.equal(response.status, 200)
  const answer = await response.json()
  assert.equal(answer.model, 'chat')
  assert.equal(answer.output[0].content[0].text, 'ready')
  assert.equal((await inference()).status, 429)
  assert.equal(hits.filter(([, path]) => path === '/v1/responses').length, 1)
  const usage = (await api('metrics')).ai.targets[0]
  assert.deepEqual([usage.windowTokens, usage.windowRequests, usage.quotaLimited], [7, 1, 1])
  await page.reload()
  await button('检查部署 demo-chat').getByText('分钟 Token 已满').waitFor()
  await page.getByLabel('筛选部署任务').selectOption('embeddings')
  assert.equal(await row('demo-chat').count(), 0)
  await page.getByLabel('筛选部署任务').selectOption('responses')
  await row('demo-chat').waitFor()
  await navigate('overview')
  const chart = page.getByRole('region', { name:'灰度流量' })
  await chart.getByText('checkout', { exact:true }).waitFor()
  await button('trial', chart).click()
  await row('checkout').getByText('灰度', { exact:true }).waitFor()
  assert.match(await row('checkout').innerText(), /trial/)
  assert.equal(await page.getByLabel('按命中服务筛选').inputValue(), 'trial')
  assert.equal(await page.getByLabel('按配置版本筛选').inputValue(), '2')

  // Return traffic to the primary. Preserve the exact match and policy.
  await navigate('routes')
  await button('编辑', row('checkout')).click()
  const split = dialog.getByRole('checkbox', { name:'启用灰度分流' })
  assert.ok(await split.isChecked())
  await split.uncheck()
  await save()
  const restored = await publish(3, '结束灰度，保留头处理')
  const active = restored.routes.find(r => r.id === 'checkout')
  assert.ok(active.exactPath && !active.canaryPercent && !active.canaryServiceId)
  await request('/orders', 'stable', true)
  const logs = (await api('metrics')).logs.filter(r => r.route === 'checkout')
  assert.deepEqual(logs.map(r => [r.revision, r.service]).sort(), [[2, 'trial'], [3, 'demo-origin']])
  await navigate('logs')
  await page.reload()
  await page.getByLabel('搜索访问日志').fill('checkout')
  await row('trial').waitFor()
  await row('demo-origin').waitFor()
  assert.equal(await row('checkout').count(), 2)
  const service = page.getByLabel('按命中服务筛选')
  const revision = page.getByLabel('按配置版本筛选')
  await service.selectOption('trial')
  assert.equal(await row('checkout').count(), 1)
  assert.match(await row('checkout').innerText(), /v2/)
  assert.equal(await row('checkout').getByText('灰度', { exact:true }).count(), 0,
    'the new revision must not reclassify historical traffic')
  await service.selectOption('')
  await revision.selectOption('3')
  assert.equal(await row('checkout').count(), 1)
  assert.match(await row('checkout').innerText(), /demo-origin/)
  await page.setViewportSize({ width:390, height:844 })
  assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth))
  assert.deepEqual(errors, [])
  console.log('PASS  UI exact path, canary preview and release, policy notes, header removal, Responses quota and service history')
} finally {
  await browser?.close()
  if (gateway?.pid && gateway.exitCode === null && !gateway.signalCode) {
    const stopped = once(gateway, 'exit')
    gateway.kill('SIGINT')
    await stopped
  }
  for (const server of origins) if (server.listening) await close(server)
  await rm(base, { recursive:true, force:true })
}
