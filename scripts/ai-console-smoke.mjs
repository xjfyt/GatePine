// Exercise the embedded admin UI, router and deployment counters with isolated
// loopback services. Only ephemeral test credentials are used by the child.
import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { randomBytes } from 'node:crypto'
import { once } from 'node:events'
import { mkdir, mkdtemp, readFile, rm } from 'node:fs/promises'
import { createServer } from 'node:http'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { setTimeout as sleep } from 'node:timers/promises'
import { chromium } from 'playwright-core'

const host = '127.0.0.1'
const secret = () => randomBytes(24).toString('hex')
const consumerKey = secret(), providerKey = secret()
const user = { username: 'operator', password: secret() }
const base = await mkdtemp(join(tmpdir(), 'gatepine-ai-ui-'))
const screenshots = process.env.GATEPINE_SCREENSHOTS
const errors = []
const models = []
let app, browser
let releaseStream
const streamGate = new Promise(resolve => { releaseStream = resolve })
async function listen(server) {
  server.listen(0, host)
  await once(server, 'listening')
  return server.address().port
}
const origin = createServer(async (req, res) => {
  try {
    if (req.url === '/health') return res.end('ready')
    assert.equal(req.method, 'POST')
    assert.equal(req.url, '/v1/chat/completions')
    assert.ok(req.headers.authorization === 'Bearer ' + providerKey)
    assert.ok(!req.headers['x-api-key'])
    let body = ''
    for await (const chunk of req) body += chunk
    const { model, stream } = JSON.parse(body)
    models.push(model)
    if (stream) {
      assert.equal(model, 'demo-chat-v2')
      res.setHeader('Content-Type', 'text/event-stream')
      res.write('data: {"choices":[{"delta":{"role":"assistant"}}]}\n\n')
      await streamGate
      // Intentionally omit usage. A successful stream with missing usage is
      // distinct from both an interrupted stream and a reported zero.
      return res.end('data: {"choices":[{"delta":{"content":"ok"},"finish_reason":"stop"}]}\n\ndata: [DONE]\n\n')
    }
    res.setHeader('Content-Type', 'application/json')
    // Exercise one successful invocation and one explicit failover.
    if (model === 'demo-chat-v1' && models.length === 2) {
      res.statusCode = 429
      return res.end('{}')
    }
    res.end(JSON.stringify({
      model, choices: [{ message: { role: 'assistant', content: 'ok' }, finish_reason: 'stop' }],
      usage: { prompt_tokens: 64, completion_tokens: 20, total_tokens: 84 },
    }))
  } catch {
    errors.push('unexpected provider request')
    res.writeHead(500).end()
  }
})

try {
  const upstream = await listen(origin)
  const reserved = createServer()
  const site = await listen(reserved)
  const placeholder = createServer()
  const admin = await listen(placeholder)
  await new Promise(done => placeholder.close(done))
  const endpoint = host + ':' + admin
  const url = 'http://' + endpoint
  const env = Object.fromEntries(Object.entries(process.env).filter(([name]) => !name.startsWith('GATEPINE_')))
  app = spawn(resolve(process.argv[2] || 'target/debug/gatepine'), ['--data-dir', base, '--admin', endpoint], {
    cwd: base, stdio: 'inherit', env: {
      ...env, GATEPINE_KEY_DEMO: consumerKey, GATEPINE_AI_DEMO: providerKey,
      GATEPINE_AI_DEMO_ORIGIN: 'http://' + host + ':' + upstream,
    },
  })
  try {
    for (let i = 0; i < 120; i++) {
      if (app.exitCode !== null) throw Error('gateway exited before startup')
      if ((await fetch(url + '/healthz').catch(() => null))?.ok) break
      await sleep(80)
    }
  } finally {
    await new Promise(done => reserved.close(done))
  }
  let token
  async function api(path, data, method = data ? 'POST' : 'GET') {
    const res = await fetch(url + '/admin/v1/' + path, {
      method, headers: {
        'Content-Type': 'application/json',
        ...(token && { Authorization: 'Bearer ' + token }),
      },
      body: data && JSON.stringify(data), redirect: 'error', signal: AbortSignal.timeout(10000),
    })
    assert.equal(res.status, 200, path + ' returned ' + res.status)
    return res.json()
  }
  token = (await api('bootstrap', user)).token
  const { listeners, services } = JSON.parse(await readFile(new URL('../examples/ai-loopback.json', import.meta.url)))
  listeners[0].port = site
  services[0].endpoints[0].port = upstream
  const routes = [{
    id: 'health', action: 'proxy', listenerId: listeners[0].id, serviceId: services[0].id,
    host, pathPrefix: '/health',
  }]
  await api('publish', { baseRevision: 0, config: { listeners, services, routes }, reason: '回环上游与普通 API' })
  const data = 'http://' + host + ':' + site
  assert.equal(await (await fetch(data + '/health')).text(), 'ready')
  assert.equal((await fetch(data + '/ai/v1/models')).status, 404)
  assert.ok(!(await api('metrics')).ai)

  browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH || undefined })
  const page = await browser.newPage({ viewport: { width: 1440, height: 960 }, locale: 'zh-CN' })
  page.setDefaultTimeout(10000)
  page.on('pageerror', err => errors.push(err.name))
  page.on('response', r => { if (r.status() >= 400) errors.push(r.status() + ' ' + new URL(r.url()).pathname) })
  const dialog = page.locator('dialog[open]')
  const button = (name, scope = page) => scope.getByRole('button', { name, exact: true })
  const input = name => dialog.getByLabel(name, { exact: true })
  async function checkLayout(name) {
    const overflow = await page.evaluate(() =>
      [document.documentElement, ...document.querySelectorAll('dialog[open],.ai-list,.ai-summary,.dispatch-map,.dispatch-map .alternatives,dialog[open] .capabilities')]
        .some(el => el.scrollWidth > el.clientWidth + 1))
    assert.ok(!overflow, name + ' horizontal overflow')
    if (!screenshots) return
    await mkdir(screenshots, { recursive: true })
    const fullPage = !await dialog.count()
    if (fullPage) await page.locator('.gp-toast.success').waitFor({ state: 'hidden' })
    const offset = fullPage && await page.evaluate(() => {
      const top = window.scrollY
      window.scrollTo({ top: 0, behavior: 'instant' })
      return top
    })
    try {
      await page.screenshot({ path: join(screenshots, name + '.png'), animations: 'disabled', fullPage })
    } finally {
      if (offset) await page.evaluate(top => window.scrollTo({ top, behavior: 'instant' }), offset)
    }
  }
  await page.goto(url)
  await page.locator('input[name=username]').fill(user.username)
  await page.locator('input[name=password]').fill(user.password)
  await page.locator('form button[type=submit]').click()
  const aiLink = page.locator('nav a[href="#ai"]')
  await aiLink.click()
  await button('配置 AI 路由').waitFor()
  await checkLayout('ai-empty')
  await button('配置 AI 路由').click()
  await button('新建路由').click()
  await input('路由标识').fill('demo-ai')
  await input('域名').fill(host)
  await input('路径前缀').fill('/ai')
  await input('生成请求 ID').check()
  await button('AI 网关', dialog).click()
  await input('策略标识').fill('demo-auth')
  await input('调用密钥环境变量名').fill('GATEPINE_KEY_DEMO')
  await button('保存到草案', dialog).click()
  await dialog.waitFor({ state: 'hidden' })
  await aiLink.click()
  await button('新增部署').click()
  assert.equal(await input('AI 路由').inputValue(), 'demo-ai')
  // Check that switching a preset back to a local service clears the
  // prospective external credential and host before the draft is saved.
  await input('供应商预设').selectOption('deepseek')
  assert.equal(await input('密钥环境变量').inputValue(), 'GATEPINE_AI_DEEPSEEK')
  await input('供应商预设').selectOption('')
  assert.equal(await input('密钥环境变量').inputValue(), '')
  assert.equal(await input('上游服务').inputValue(), services[0].id)
  await input('模型别名').fill('chat')
  await input('部署标识').fill('chat-primary')
  await input('上游模型').fill('demo-chat-v1')
  await input('限定模型能力').check()
  await input('密钥环境变量').fill('GATEPINE_AI_DEMO')
  await dialog.getByText('GATEPINE_AI_DEMO_ORIGIN=http://' + host + ':' + upstream, { exact: true }).waitFor()
  await page.locator('.gp-toast').waitFor({ state: 'hidden' })
  await checkLayout('ai-edit')
  await button('保存到草案', dialog).click()
  await button('chat').click()
  await button('添加同名部署', dialog).click()
  assert.equal(await input('模型别名').inputValue(), 'chat')
  await input('部署标识').fill('chat-backup')
  await input('上游模型').fill('demo-chat-v2')
  await input('限定模型能力').check()
  assert.ok(await input('流式用量').isDisabled())
  await input('流式输出').check()
  await input('流式用量').check()
  await input('流式输出').uncheck()
  assert.ok(!(await input('流式用量').isChecked()))
  await input('流式输出').check()
  await input('密钥环境变量').fill('GATEPINE_AI_DEMO')
  await dialog.locator('summary').click()
  await input('优先级').fill('1')
  await button('保存到草案', dialog).click()
  await dialog.waitFor({ state: 'hidden' })
  const plan = page.getByRole('region', { name: '别名调度' })
  await button('流式输出', plan).click()
  await button('检查部署 chat-backup', plan).waitFor()
  await button('检查部署 chat-primary', plan).waitFor({ state: 'hidden' })
  await button('工具调用', plan).click()
  await plan.getByText(/当前别名没有允许/).waitFor()
  await button('基础请求', plan).click()
  assert.equal((await fetch(data + '/ai/v1/models')).status, 404)
  await button('预览发布').click()
  await page.getByText('预检通过', { exact: true }).waitFor()
  await page.getByLabel('发布说明').fill('启用回环模型和备用部署')
  const published = page.waitForResponse(r => r.url().endsWith('/publish'))
  await button('确认发布').click()
  assert.equal((await published).status(), 200)
  const { revision, config } = await api('config')
  assert.equal(revision, 2)
  assert.equal(config.services.length, 1)
  assert.equal(config.policies[0].apiKeyEnv, 'GATEPINE_KEY_DEMO')
  assert.deepEqual(config.routes.find(r => r.id === 'demo-ai').policyIds, ['demo-auth'])
  assert.deepEqual(config.aiTargets.map(t => [t.id, t.priority]), [['chat-primary', 0], ['chat-backup', 1]])
  assert.deepEqual(config.aiTargets.map(t => t.capabilities), [[], ['stream']])
  assert.ok(![consumerKey, providerKey].some(key => JSON.stringify(config).includes(key)))
  assert.equal(await (await fetch(data + '/health')).text(), 'ready')
  assert.equal((await fetch(data + '/ai/v1/models')).status, 401)
  const list = await fetch(data + '/ai/v1/models', { headers: { 'X-API-Key': consumerKey } })
  assert.equal(list.status, 200)
  assert.deepEqual((await list.json()).data.map(m => m.id), ['chat'])
  for (let i = 0; i < 2; i++) {
    const res = await fetch(data + '/ai/v1/chat/completions', {
      method: 'POST', headers: { 'Content-Type': 'application/json', Authorization: 'Bearer ' + consumerKey },
      body: JSON.stringify({ model: 'chat', messages: [{ role: 'user', content: 'hello' }] }),
      signal: AbortSignal.timeout(10000), redirect: 'error',
    })
    assert.equal(res.status, 200)
    const completion = await res.json()
    assert.equal(completion.model, 'chat')
    assert.equal(completion.choices[0].message.content, 'ok')
  }
  assert.deepEqual(models, ['demo-chat-v1', 'demo-chat-v1', 'demo-chat-v2'])
  const { ai, llm } = await api('metrics')
  assert.deepEqual(ai.targets.map(t => [t.id, t.requests, t.errors, t.active, t.usageSamples]), [
    ['chat-primary', 2, 1, 0, 1], ['chat-backup', 1, 0, 0, 1],
  ])
  assert.deepEqual([llm.inputTokens, llm.outputTokens, llm.usageSamples], [128, 40, 2])
  const decision = ai.recent.find(r => r.events.some(e => e.status === 429))
  assert.deepEqual(decision.events.map(e => e.status), [429, 200])

  await page.reload()
  await page.locator('.ai-summary').getByText('168', { exact: true }).waitFor()
  await page.locator('.ai-summary').getByText(/覆盖 66.67% · 未知 1/).waitFor()
  await page.locator('summary').filter({ hasText: '最近调度' }).click()
  await page.getByLabel('按请求 ID 筛选调度').fill(decision.requestId)
  const events = page.getByRole('list', { name: '部署选择经过' })
  await events.getByText(/上游错误 429/).waitFor()
  await events.getByText('上游响应 200').waitFor()
  const search = page.getByRole('searchbox', { name: '搜索部署' })
  await search.fill('demo-chat-v2')
  assert.equal(await page.locator('.ai-list tbody tr').count(), 1)
  await search.clear()
  assert.equal(await page.locator('.ai-list tbody tr').count(), 2)
  await search.blur()
  await checkLayout('ai-active')
  await page.setViewportSize({ width: 390, height: 844 })
  await checkLayout('ai-mobile')
  await button('查看部署').last().click()
  await dialog.getByText(/输入 64 · 输出 20 · 1 次回报/).waitFor()
  await dialog.getByText(/POST \/ai\/v1\/chat\/completions/).waitFor()
  await checkLayout('ai-detail-mobile')
  await button('编辑部署', dialog).click()
  assert.equal(await input('部署标识').inputValue(), 'chat-backup')
  await checkLayout('ai-edit-mobile')
  await button('取消', dialog).click()
  const readerPassword = secret()
  await api('users/observer', { password: readerPassword, role: 'viewer', disabled: false }, 'PUT')
  const viewer = await browser.newPage({ locale: 'zh-CN' })
  viewer.setDefaultTimeout(10000)
  viewer.on('pageerror', err => errors.push(err.name))
  await viewer.goto(url + '/#ai')
  await viewer.locator('input[name=username]').fill('observer')
  await viewer.locator('input[name=password]').fill(readerPassword)
  await viewer.locator('form button[type=submit]').click()
  await viewer.locator('.ai-summary').getByText('168', { exact: true }).waitFor()
  for (const name of ['新增部署', '编辑部署', '移除部署', '预览发布']) {
    assert.equal(await button(name, viewer).count(), 0, 'unexpected viewer action ' + name)
  }
  await button('查看部署', viewer).first().click()
  await viewer.getByText(/输入 64 · 输出 20 · 1 次回报/).waitFor()
  assert.equal(await button('添加同名部署', viewer).count(), 0)
  assert.equal(await button('编辑部署', viewer).count(), 0)
  await page.bringToFront()
  const stream = await fetch(data + '/ai/v1/chat/completions', {
    method: 'POST', headers: { 'Content-Type': 'application/json', Authorization: 'Bearer ' + consumerKey },
    body: JSON.stringify({ model: 'chat', stream: true, messages: [{ role: 'user', content: 'hello' }] }),
    signal: AbortSignal.timeout(30000),
  })
  assert.equal(stream.status, 200)
  await page.goto(url + '/#overview')
  await page.reload()
  const panel = page.getByRole('region', { name: 'LLM 推理统计' })
  await panel.getByText(/活动流\s*1/).waitFor()
  assert.equal(await panel.getByText(/首字\s*\d+ 次/).count(), 0)
  releaseStream()
  assert.match(await stream.text(), /\[DONE\]/)
  await page.reload()
  await panel.getByText(/活动流\s*0/).waitFor()
  await panel.getByText(/首字\s*1 次/).waitFor()
  await panel.getByText(/用量未知 1 次/).waitFor()
  await checkLayout('ai-stream-mobile')
  await page.goto(url + '/#ai')
  await button('查看部署').last().click()
  await dialog.getByText(/成功请求中有 1 次缺少完整用量/).waitFor()
  await page.keyboard.press('Escape')
  await dialog.waitFor({ state: 'hidden' })

  // Same alias, different tasks. All previews run locally and must leave the
  // provider call count unchanged. The third deployment is created in the UI.
  const before = models.length
  const responses = {
    ...config.aiTargets[0], task: 'responses', id: 'text-only', model: 'demo-text',
    weight: 1, capabilities: undefined,
  }
  await api('publish', {
    baseRevision: revision, reason: '无状态文本与指定格式',
    config: { ...config, aiTargets: [...config.aiTargets, responses,
      { ...responses, id: 'schema-only', model: 'demo-schema', weight: 3, capabilities: ['jsonSchema'] }] },
  })
  await page.reload()
  await button('Responses', plan).click()
  await button('流式输出', plan).click()
  await button('检查部署 text-only', plan).waitFor()
  await button('检查部署 text-only', plan).click()
  await dialog.getByText('当前部署未声明函数调用能力。').waitFor()
  await page.keyboard.press('Escape')
  await dialog.waitFor({ state: 'hidden' })
  await button('函数调用', plan).click()
  await plan.getByText(/当前别名没有允许/).waitFor()
  await button('移除 函数调用 · 1 个候选', plan).click()
  assert.equal(await button('流式输出', plan).getAttribute('aria-pressed'), 'true')
  await button('检查部署 text-only', plan).waitFor()
  await button('JSON Schema', plan).click()
  await plan.getByText(/当前别名没有允许/).waitFor()
  await page.setViewportSize({ width: 320, height: 700 })
  await checkLayout('ai-responses-empty')
  await button('新增部署').click()
  await input('部署标识').fill('schema-stream')
  await input('模型别名').fill('chat')
  await input('上游模型').fill('demo-structured')
  await input('任务类型').selectOption('responses')
  await dialog.getByText(/默认支持文本和文本流/).waitFor()
  await input('限定模型能力').check()
  assert.equal(await input('流式用量').count(), 0)
  assert.equal(await input('图片输入').count(), 0)
  await input('函数调用').check()
  await dialog.getByText(/每轮最多一次函数调用/).waitFor()
  await dialog.getByText(/当前只接收非流式请求/).waitFor()
  await input('流式输出').check()
  await input('JSON Schema').check()
  await input('JSON 对象').check()
  await input('任务类型').selectOption('embeddings')
  await input('任务类型').selectOption('responses')
  for (const label of ['流式输出', '函数调用', 'JSON Schema', 'JSON 对象']) assert.equal(await input(label).isChecked(), false)
  await input('流式输出').check()
  await input('函数调用').check()
  await input('JSON Schema').check()
  await input('限定模型能力').uncheck()
  await input('限定模型能力').check()
  for (const label of ['流式输出', '函数调用', 'JSON Schema']) assert.ok(await input(label).isChecked())
  await checkLayout('ai-responses-form')
  await button('保存到草案', dialog).click()
  await dialog.waitFor({ state: 'hidden' })
  const candidates = plan.locator('button.node')
  assert.equal(await candidates.count(), 1)
  await button('检查部署 schema-stream', plan).waitFor()
  await button('流式输出', plan).click()
  assert.deepEqual(await candidates.locator('b').allTextContents(), ['75%', '25%'])
  await button('函数调用', plan).click()
  await button('流式输出', plan).click()
  assert.deepEqual(await candidates.locator('b').allTextContents(), ['100%'])
  await button('检查部署 schema-stream', plan).waitFor()
  await button('JSON 对象', plan).click()
  assert.equal(await button('JSON Schema', plan).getAttribute('aria-pressed'), 'false')
  assert.equal(await button('函数调用', plan).getAttribute('aria-pressed'), 'true')
  await plan.getByText(/当前别名没有允许/).waitFor()
  await checkLayout('ai-responses-functions')
  await button('移除 JSON 对象 · 1 个候选', plan).click()
  await button('检查部署 schema-stream', plan).waitFor()
  assert.equal(await button('函数调用', plan).getAttribute('aria-pressed'), 'true')
  assert.equal(await button('流式输出', plan).getAttribute('aria-pressed'), 'true')
  await button('对话', plan).click()
  assert.equal(await button('基础请求', plan).getAttribute('aria-pressed'), 'true')
  await page.setViewportSize({ width: 1440, height: 960 })
  await button('预览发布').click()
  await page.getByText('预检通过', { exact: true }).waitFor()
  await page.getByLabel('发布说明').fill('在单个 Responses 部署启用流式 JSON Schema 和函数调用')
  const accepted = page.waitForResponse(r => r.url().endsWith('/publish'))
  await button('确认发布').click()
  assert.equal((await accepted).status(), 200)
  const current = await api('config')
  assert.deepEqual(current.config.aiTargets.find(t => t.id === 'schema-stream').capabilities, ['stream', 'tools', 'jsonSchema'])
  assert.equal(current.config.aiTargets.find(t => t.id === 'text-only').capabilities, undefined)
  await viewer.reload()
  const readPlan = viewer.getByRole('region', { name: '别名调度' })
  for (const key of ['Responses', '流式输出', '函数调用', 'JSON Schema']) await button(key, readPlan).click()
  assert.equal(await readPlan.locator('button.node').count(), 1)
  await button('检查部署 schema-stream', readPlan).click()
  await viewer.locator('dialog').getByText(/通过 text.format 指定/).waitFor()
  await viewer.locator('dialog').getByText(/每轮最多一次函数调用/).waitFor()
  await viewer.locator('dialog').getByText('流式输出 · 函数调用 · JSON Schema', { exact: true }).waitFor()
  assert.equal(await button('编辑部署', viewer).count(), 0)
  assert.equal(models.length, before)
  await viewer.close()
  console.log('PASS  Responses preview, legacy stream, function and format intersection, alternatives, shares, published declarations, mobile and viewer')
  assert.deepEqual(errors, [])
  console.log('PASS  AI console, draft capabilities, dispatch preview, route + policy, API coexistence, 429 failover history, active SSE, first content, missing usage, credential isolation, 168 reported tokens, viewer controls, mobile layout')
} finally {
  releaseStream()
  await browser?.close()
  if (app?.pid && app.exitCode === null) {
    const stopped = once(app, 'exit')
    app.kill('SIGINT')
    await stopped
  }
  origin.close()
  await rm(base, { recursive: true, force: true })
}
