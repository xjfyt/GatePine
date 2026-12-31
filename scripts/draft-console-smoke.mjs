// Run against a disposable, loopback-only gateway. No browser profile is shared.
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
const base = await mkdtemp(join(tmpdir(), 'gatepine-draft-ui-'))
const secret = () => randomBytes(24).toString('hex')
const owner = { username:'owner', password:secret(), bootstrapToken:secret() }
const alice = { username:'alice', password:secret() }
const bob = { username:'bob', password:secret() }
const draft = '192.0.2.0/24'
const current = '198.51.100.0/24'
const desktop = { width:1440, height:950 }
const servers = []
const errors = []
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
  const listener = { id:'ingress', protocol:'http', bind:host, port:site.address().port }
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
  async function api(path, body, method = body ? 'POST' : 'GET') {
    const res = await call(admin + '/admin/v1/' + path, {
      method, headers:{ 'Content-Type':'application/json', ...(token && { Authorization:'Bearer ' + token }) },
      body:body && JSON.stringify(body),
    })
    assert.equal(res.status, 200, path + ' returned ' + res.status)
    return res.json()
  }
  token = (await api('bootstrap', owner)).token
  for (const {username,password} of [alice, bob]) {
    await api('users/' + username, { role:'operator', password }, 'PUT')
  }
  await close(site)
  assert.equal((await api('publish', {
    baseRevision:0, config:{ listeners:[listener] }, reason:'草案恢复测试',
  })).revision, 1)

  browser = await chromium.launch({ executablePath:process.env.CHROMIUM_PATH || undefined })
  const page = await browser.newPage({ viewport:desktop, locale:'zh-CN' })
  page.setDefaultTimeout(15000)
  page.on('pageerror', err => errors.push(err.name))
  page.on('dialog', dialog => dialog.accept())
  const dialog = page.locator('dialog[open]')
  const button = (name, scope = page) => scope.getByRole('button', { name, exact:true })
  const preview = button('预览发布')
  const username = page.locator('input[name=username]')
  const oldDraft = button('导出旧草案')
  const listeners = page.locator('nav a[href="#listeners"]')
  async function login(user, conflict = false) {
    await username.fill(user.username)
    await page.locator('input[name=password]').fill(user.password)
    await page.locator('form button[type=submit]').click()
    if (conflict) {
      await oldDraft.waitFor()
      return
    }
    await listeners.click()
    await page.locator('tbody tr').filter({ hasText:'ingress' }).waitFor()
  }
  async function logout() {
    await button('退出登录').click()
    await username.waitFor()
  }
  async function edit() {
    await button('编辑', page.locator('tbody tr').filter({ hasText:'ingress' })).click()
    await dialog.getByLabel('可信代理 IP 或网段', { exact:true }).fill(draft)
    await button('保存到草案', dialog).click()
    await dialog.waitFor({ state:'hidden' })
    assert.ok(await preview.isEnabled())
  }
  async function checkConfig(expected, dirty = false) {
    assert.equal(await button('放弃草案').count(), Number(dirty), 'unexpected draft state')
    await button('配置文件').click()
    const config = JSON.parse(await dialog.getByLabel('配置 JSON').inputValue())
    assert.deepEqual(config.listeners[0].trustedProxies ?? [], [expected])
    await button('取消', dialog).click()
    await dialog.waitFor({ state:'hidden' })
  }
  async function expire(path) {
    const route = '**/admin/v1/' + path
    await page.route(route, r => r.fulfill({ status:401, json:{ error:'会话过期' } }), { times:1 })
    const response = page.waitForResponse(route)
    if (path === 'preview') await preview.click()
    assert.equal((await response).status(), 401)
    await username.waitFor()
    assert.equal(await page.evaluate(marker => [localStorage, sessionStorage].some(store =>
      Object.values(store).some(value => value.includes(marker))), draft), false)
  }

  await page.goto(admin)
  await login(alice)
  await edit()
  await expire('metrics')
  await login(alice)
  await checkConfig(draft, true)
  await expire('preview')
  await login(alice)
  await checkConfig(draft, true)

  // A concurrent change must never become the implicit base of the old draft.
  await expire('preview')
  const config = { listeners:[{ ...listener, trustedProxies:[current] }] }
  assert.equal((await api('publish', { baseRevision:1, config, reason:'其他管理员发布' })).revision, 2)
  await login(alice, true)
  assert.ok((await dialog.innerText()).includes('线上 v2'))
  await page.setViewportSize({ width:390, height:844 })
  await oldDraft.waitFor()
  assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth))
  const pending = page.waitForEvent('download')
  await oldDraft.click()
  const download = await pending
  const old = JSON.parse(await readFile(await download.path(), 'utf8'))
  assert.deepEqual(old.listeners[0].trustedProxies, [draft])
  await download.delete()
  assert.equal(await oldDraft.count(), 1)
  await button('丢弃旧草案').click()
  await oldDraft.waitFor({ state:'hidden' })
  await page.setViewportSize(desktop)
  await listeners.click()
  await checkConfig(current)
  assert.ok(await preview.isDisabled())

  // Expiry racing with an intentional logout must not recover the draft or
  // let the old request's delayed response clear a subsequent login.
  await edit()
  const outgoing = '**/admin/v1/logout'
  let release
  const held = new Promise(resolve => { release = resolve })
  await page.route(outgoing, async route => {
    const response = await route.fetch()
    await held
    await route.fulfill({ response })
  }, { times:1 })
  const started = page.waitForRequest(outgoing)
  await button('退出登录').click()
  await started
  try {
    await username.waitFor()
    await login(alice)
    await checkConfig(current)
  } finally {
    const returned = page.waitForResponse(outgoing)
    release()
    assert.equal((await returned).status(), 200)
  }
  await checkConfig(current)
  await edit()
  await expire('preview')
  await login(bob)
  await checkConfig(current)
  assert.equal(await oldDraft.count(), 0)

  // A newly created account must not inherit a previous user's draft.
  await edit()
  await expire('preview')
  await api('users/bob', undefined, 'DELETE')
  await api('users/bob', { role:'operator', password:bob.password }, 'PUT')
  await login(bob)
  await checkConfig(current)
  assert.equal(await oldDraft.count(), 0)
  await logout()
  await login(alice)
  await checkConfig(current)

  // The gateway revokes Alice's real session on a role change.
  await edit()
  await api('users/alice', { role:'viewer' }, 'PUT')
  await username.waitFor()
  await login(alice)
  await checkConfig(current)
  assert.equal(await preview.count(), 0)
  assert.equal(await oldDraft.count(), 0)
  const live = await api('config')
  assert.equal(live.revision, 2)
  assert.deepEqual(live.config.listeners[0].trustedProxies, [current])
  assert.deepEqual(errors, [])
  console.log('PASS  draft recovery after expiry, revision drift, export, logout, account switch, recreation and demotion')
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
