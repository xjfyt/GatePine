// Drop only the browser response after a real commit on a disposable loopback gateway.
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
const base = await mkdtemp(join(tmpdir(), 'gatepine-operations-ui-'))
const secret = () => randomBytes(24).toString('hex')
const owner = { username:'owner', password:secret(), bootstrapToken:secret() }
const servers = []
let gateway, browser
async function reserve() {
  const server = createServer()
  servers.push(server)
  server.listen(0, host)
  await once(server, 'listening')
  return server
}
const close = server => new Promise(done => server.close(done))
const call = (url, options) => fetch(url, { redirect:'error', signal:AbortSignal.timeout(10000), ...options })

try {
  const site = await reserve(), control = await reserve()
  const endpoint = host + ':' + control.address().port
  const admin = 'http://' + endpoint
  const config = { listeners:[{ id:'ingress', protocol:'http', bind:host, port:site.address().port }] }
  const env = Object.fromEntries(Object.entries(process.env).filter(([name]) => !name.startsWith('GATEPINE_')))
  await close(control)
  gateway = spawn(resolve(process.argv[2] || 'target/debug/gatepine'), ['--data-dir', base, '--admin', endpoint], {
    cwd:base, env:{ ...env, GATEPINE_BOOTSTRAP_TOKEN:owner.bootstrapToken }, stdio:'inherit',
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
  token = (await api('bootstrap', owner)).token
  await close(site)
  await api('publish', { baseRevision:0, config, reason:'初始监听' })

  browser = await chromium.launch({ executablePath:process.env.CHROMIUM_PATH || undefined })
  const page = await browser.newPage({ viewport:{width:1440,height:950}, locale:'zh-CN' })
  page.setDefaultTimeout(15000)
  const errors = [], writes = [], checks = []
  page.on('pageerror', err => errors.push(err.name))
  page.on('request', req => {
    const path = new URL(req.url()).pathname
    if (path.startsWith('/admin/v1/operations/')) checks.push(path.split('/').at(-1))
    if (path.endsWith('/preview') && 'operationId' in req.postDataJSON()) errors.push('unexpected preview ID')
  })
  let supersede = false
  await page.route(/\/admin\/v1\/(publish|rollback)$/, async route => {
    const { operationId } = route.request().postDataJSON()
    const response = await route.fetch()
    writes.push(operationId)
    if (response.status() !== 200) return route.fulfill({ response })
    if (supersede) await api('publish', { baseRevision:(await response.json()).revision, config, reason:'后续变更' })
    await route.abort('failed')
  })

  const dialog = page.locator('dialog[open]')
  const button = (name, scope = page) => scope.getByRole('button', { name, exact:true })
  async function mobile() {
    await page.setViewportSize({width:375,height:812})
    assert.ok(await dialog.evaluate(el => el.scrollWidth<=el.clientWidth+1 && el.clientWidth<=innerWidth))
    await page.setViewportSize({width:1440,height:950})
  }
  async function publish(source) {
    await page.locator('nav a[href="#listeners"]').click()
    await button('编辑', page.locator('tbody tr').filter({ hasText:'ingress' })).click()
    await dialog.getByLabel('可信代理 IP 或网段', {exact:true}).fill(source)
    await button('保存到草案', dialog).click()
    await button('预览发布').click()
    await dialog.getByText('预检通过', { exact:true }).waitFor()
    await dialog.getByLabel('发布说明').fill('调整可信来源')
    await button('确认发布', dialog).click()
  }
  async function applied(revision) {
    await dialog.waitFor({ state:'hidden' })
    await page.locator('a.gp-revision').filter({hasText:new RegExp('^v'+revision+'$')}).waitFor()
    assert.equal((await api('config')).revision, revision)
    assert.equal(writes.length, revision-1)
    assert.equal(checks.at(-1), writes.at(-1))
    assert.equal(await button('放弃草案').count(), 0)
  }
  await page.goto(admin)
  await page.locator('input[name=username]').fill(owner.username)
  await page.locator('input[name=password]').fill(owner.password)
  await page.locator('form button[type=submit]').click()
  await publish('192.0.2.0/24')
  await applied(2)

  await page.route('**/admin/v1/operations/*', route => route.fulfill({
    json:{ status:'unknown', currentRevision:2 },
  }), { times:1 })
  await publish('198.51.100.0/24')
  const retry = button('重新核对', dialog)
  await retry.waitFor()
  await mobile()
  assert.equal(await dialog.getByRole('button', {name:'确认发布', disabled:false}).count(), 0)
  assert.equal(checks.at(-1), writes[1])
  await retry.click()
  await applied(3)

  await page.locator('nav a[href="#releases"]').click()
  await button('回滚', page.locator('tbody tr').filter({ hasText:'初始监听' })).click()
  const reason = dialog.getByLabel('回滚原因')
  const rollback = button('确认回滚并发布', dialog)
  await reason.fill('测'.repeat(301))
  assert.equal((await reason.inputValue()).length, 301)
  if (await rollback.count() && await rollback.isEnabled()) {
    await rollback.click()
    await dialog.getByRole('alert').filter({hasText:'300'}).waitFor()
  }
  assert.equal(writes.length, 2)
  const valid = '🌲'.repeat(300)
  await reason.fill(valid)
  assert.equal(await reason.inputValue(), valid)
  await mobile()
  await rollback.click()
  await applied(4)
  assert.ok((await api('revisions'))[0].reason.endsWith(valid))
  assert.deepEqual((await api('config')).config.listeners[0].trustedProxies ?? [], [])

  supersede = true
  await publish('203.0.113.0/24')
  await dialog.getByText(/已被/).first().waitFor()
  await page.keyboard.press('Escape')
  await button('配置文件').click()
  const draft = JSON.parse(await dialog.getByLabel('配置 JSON').inputValue())
  assert.deepEqual(draft.listeners[0].trustedProxies, ['203.0.113.0/24'])
  assert.equal((await api('config')).revision, 6)
  assert.equal(writes.length, 4)
  for (const id of writes) assert.match(id, /^[0-9a-f]{32}$/)
  assert.equal(new Set(writes).size, writes.length)
  assert.deepEqual(checks, [writes[0], writes[1], writes[1], writes[2], writes[3]])
  assert.deepEqual(errors, [])
  console.log('PASS  UI lost publish and rollback replies, manual reconciliation, Unicode reasons and superseded drafts')
} finally {
  await browser?.close()
  if (gateway?.pid && gateway.exitCode === null && !gateway.signalCode) {
    const stopped = once(gateway, 'exit')
    gateway.kill('SIGINT')
    await stopped
  }
  for (const server of servers) if (server.listening) await close(server)
  await rm(base, { recursive:true, force:true })
}
