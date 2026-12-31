// Use only this process's isolated loopback gateway. Seed two local, temporary
// audit tables to test pagination with tied timestamps without hundreds of logins.
import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { randomBytes } from 'node:crypto'
import { once } from 'node:events'
import { mkdir, mkdtemp, rm } from 'node:fs/promises'
import { createServer } from 'node:net'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { DatabaseSync } from 'node:sqlite'
import { setTimeout as sleep } from 'node:timers/promises'
import { chromium } from 'playwright-core'

const base = await mkdtemp(join(tmpdir(),'gatepine-audit-ui-'))
const data = join(base,'data')
const host = '127.0.0.1'
const secret = ()=>randomBytes(24).toString('hex')
const owner = { username:'owner', password:secret(), bootstrapToken:secret() }
const viewer = { username:'observer', password:secret(), role:'viewer' }
const screenshots = process.env.GATEPINE_SCREENSHOTS
const expected = new Set()
const moment = '2025-01-15T12:00:10.123Z'
const audit = '/admin/v1/audit/page'
const desktop = {width:1440,height:950}
const control = createServer()
let browser, gateway

function seed(identity, rows) {
  const db = new DatabaseSync(join(data,identity?'auth.db':'gateway.db'), {timeout:5000})
  try {
    const stmt = db.prepare(identity
      ? 'INSERT INTO auth_audit(actor,action,detail,created) VALUES(?,?,?,?)'
      : 'INSERT INTO audit(actor,action,detail,created_at) VALUES(?,?,?,?)')
    db.exec('BEGIN IMMEDIATE')
    for(const values of rows) stmt.run(...values)
    db.exec('COMMIT')
  } finally {
    db.close()
  }
}
function samples(identity,n) {
  return Array.from({length:n},(_,i)=>{
    const kind = identity ? ['login','token.rotate','oidc.denied'] : ['publish','certificate.import']
    const detail = 'AUD-' + (identity?'i':'c') + '-' + String(i).padStart(3,'0')
    expected.add(detail)
    return [i%3 ? 'ops' : 'ops-team',kind[i%kind.length],detail,moment]
  })
}

try {
  control.listen(0,host)
  await once(control,'listening')
  const endpoint = host+':'+control.address().port
  const admin = 'http://'+endpoint
  const env = Object.fromEntries(Object.entries(process.env).filter(([key])=>!key.startsWith('GATEPINE_')))
  await new Promise(done=>control.close(done))
  gateway = spawn(resolve(process.argv[2] || 'target/debug/gatepine'),['--data-dir',data,'--admin',endpoint],{
    cwd:base,stdio:'inherit',env:{...env,GATEPINE_BOOTSTRAP_TOKEN:owner.bootstrapToken},
  })
  await once(gateway,'spawn')
  for(let i=0;;i++) {
    if(gateway.exitCode!==null || gateway.signalCode) throw Error('isolated gateway exited during startup')
    if((await fetch(admin+'/healthz',{signal:AbortSignal.timeout(1000)}).catch(()=>null))?.ok) break
    assert.ok(i<120,'isolated gateway did not become ready')
    await sleep(75)
  }
  async function save(path,body,token) {
    const reply = await fetch(admin+'/admin/v1/'+path,{
      method:token?'PUT':'POST',redirect:'error',signal:AbortSignal.timeout(12000),
      headers:{'Content-Type':'application/json',...(token && {Authorization:'Bearer '+token})},
      body:JSON.stringify(body),
    })
    assert.equal(reply.status,200,path)
    return reply.json()
  }
  const session = await save('bootstrap',owner)
  await save('users/'+viewer.username,{role:viewer.role,password:viewer.password},session.token)
  seed(false,samples(false,186))
  seed(true,samples(true,218))

  browser = await chromium.launch({executablePath:process.env.CHROMIUM_PATH||undefined})
  const page = await browser.newPage({viewport:desktop,locale:'zh-CN',timezoneId:'Asia/Shanghai'})
  const errors = []
  page.on('pageerror',err=>errors.push(err.name))
  page.setDefaultTimeout(12000)
  const panel = page.locator('.audit-panel')
  const field = name=>panel.getByLabel(name,{exact:true})
  const button = (name,scope=panel)=>scope.getByRole('button',{name,exact:true})
  const pager = panel.getByRole('group',{name:'审计翻页',exact:true})
  const rows = panel.locator('tbody tr')
  const details = panel.locator('td.op-wrap')
  const keyword = panel.getByRole('searchbox')
  const navigate = id=>page.locator('nav a[href="#'+id+'"]').click()
  const turn = name=>button(name,pager).click()
  const login = async user=>{
    await page.locator('input[name=username]').fill(user.username)
    await page.locator('input[name=password]').fill(user.password)
    await page.locator('form button[type=submit]').click()
    await page.locator('nav').waitFor()
  }
  async function change(trigger,options={}) {
    const pending = page.waitForResponse(res=>{
      const url = new URL(res.url())
      return url.pathname===audit && Object.entries(options).every(([k,v])=>url.searchParams.get(k)===v)
    })
    const [res] = await Promise.all([pending, trigger()])
    assert.equal(res.status(),200,'audit page')
    const result = await res.json()
    await page.waitForFunction(expected=>{
      const shown = [...document.querySelectorAll('.audit-panel td.op-wrap')].map(td=>td.textContent)
      return JSON.stringify(shown)===JSON.stringify(expected) && !document.querySelector('.audit-panel [aria-busy=true]')
    },result.items.map(row=>row.detail || '—'))
    return result
  }
  async function capture(name,width) {
    await page.setViewportSize({width,height:900})
    await page.evaluate(()=>window.scrollTo(0,0))
    for(const area of [page.locator('html'),panel,panel.locator('.ops-scroll')]) {
      assert.ok(await area.evaluate(el=>el.scrollWidth<=el.clientWidth+1 && el.clientWidth<=innerWidth),name+' overflow')
    }
    if(screenshots) {
      await mkdir(screenshots,{recursive:true})
      await page.screenshot({path:join(screenshots,'audit-'+name+'.png'),animations:'disabled'})
    }
  }

  await page.goto(admin)
  await login(owner)
  await change(()=>navigate('audit'),{limit:'20',cursor:null})
  await button('更多筛选').click()
  await change(()=>field('每页条数').selectOption('100'),{limit:'100'})
  const first = await change(()=>keyword.fill('aud-'),{q:'aud-',cursor:null})
  assert.equal(first.items.length,100)
  await capture('filters',1440)
  await capture('filters-mobile',375)
  await page.setViewportSize(desktop)

  // Backdated rows arriving after the first page must also stay outside its range.
  seed(false,[['ops','publish','AUD-new','2025-01-15T13:10:00.000Z']])
  seed(true,[['ops','login','AUD-backdated','2025-01-15T11:00:00.000Z']])
  const seen = await details.allTextContents()
  let current=first
  while(current.nextCursor) {
    assert.ok(seen.length<expected.size)
    current=await change(()=>turn('下一页'),{cursor:current.nextCursor,q:'aud-',limit:'100'})
    seen.push(...await details.allTextContents())
  }
  assert.equal(seen.length,expected.size)
  assert.deepEqual(new Set(seen),expected)
  assert.ok(await button('下一页',pager).isDisabled())
  await change(()=>turn('上一页'))
  await change(()=>turn('回到首页'),{cursor:first.cursor})
  assert.deepEqual(await details.allTextContents(),seen.slice(0,100))
  await change(()=>button('刷新').click(),{q:'aud-',cursor:null})
  assert.equal(await details.first().textContent(),'AUD-new')

  const initialRows = await details.allTextContents()
  const intercept = (status,error)=>page.route('**'+audit+'?*',route=>route.fulfill({status,json:{error}}),{times:1})
  await intercept(503,'稍后再试')
  await turn('下一页')
  await panel.getByText('稍后再试').waitFor()
  assert.deepEqual(await details.allTextContents(),initialRows)
  await change(()=>turn('下一页'))
  await intercept(409,'cursor expired')
  await turn('上一页')
  await panel.getByRole('alert').filter({hasText:'查询已失效'}).waitFor()
  assert.equal(await rows.count(),0)
  await change(()=>button('重新查询').click(),{cursor:null})

  // A late matching response must not replace the newer query.
  const held = Promise.withResolvers(), release = Promise.withResolvers()
  await page.route('**'+audit+'?*',async route=>{
    const response = await route.fetch()
    held.resolve()
    await release.promise
    await route.fulfill({response})
  },{times:1})
  const delayed = page.waitForResponse(res=>new URL(res.url()).searchParams.get('q')==='AUD-c-003')
  await keyword.fill('AUD-c-003')
  try {
    await Promise.race([held.promise,sleep(5000,undefined,{ref:false}).then(()=>{throw Error('audit request not observed')})])
    await change(()=>keyword.fill('AUD-i-008'),{q:'AUD-i-008'})
  } finally {
    release.resolve()
  }
  await (await delayed).finished()
  await page.evaluate(()=>new Promise(done=>requestAnimationFrame(()=>requestAnimationFrame(done))))
  assert.deepEqual(await details.allTextContents(),['AUD-i-008'])
  await change(()=>button('重置筛选').click(),{cursor:null,limit:'20',q:null})
  await change(()=>field('事件来源').selectOption('identity'),{source:'identity'})
  assert.equal(await button('配置发布').count(),0)
  await change(()=>button('登录失败').click(),{category:'denied'})
  await change(()=>field('筛选动作').selectOption('oidc.denied'),{action:'oidc.denied'})
  await change(()=>field('起始时间（含）').fill('2025-01-15T20:00'),{from:'2025-01-15T12:00:00.000Z'})
  await change(()=>field('结束时间（不含）').fill('2025-01-15T20:01'),{until:'2025-01-15T12:01:00.000Z'})
  const exact=await change(()=>button('ops').first().click(),{actor:'ops'})
  assert.ok(exact.items.length>0 && exact.items.every(row=>row.source==='identity' && row.actor==='ops' && row.action==='oidc.denied'))
  await change(()=>field('事件来源').selectOption('config'),{source:'config',category:null,action:null})
  await change(()=>button('证书导入').click(),{category:'certificate'})
  assert.ok((await details.allTextContents()).every(detail=>detail.startsWith('AUD-c-')))

  await navigate('users')
  await change(()=>button('身份审计',page).click(),{source:'identity',q:null,limit:'20'})
  assert.equal(await button('证书导入').count(),0)
  await button('更多筛选').click()
  assert.equal(await field('事件来源').count(),0)
  await capture('identity-mobile',360)
  await page.setViewportSize(desktop)
  await intercept(401,'会话已过期')
  await button('刷新').click()
  await login(viewer)
  await change(()=>navigate('audit'),{source:null,cursor:null,q:null})
  assert.equal(await page.locator('nav a[href="#users"]').count(),0)
  assert.equal(await keyword.inputValue(),'')
  assert.deepEqual(errors,[])
  console.log('PASS  UI audit, 404 mixed events, tied timestamps, concurrent inserts, filters, cursor recovery, stale replies, mobile and viewer')
} finally {
  await browser?.close()
  if(gateway?.pid && gateway.exitCode===null && !gateway.signalCode) {
    const stopped=once(gateway,'exit')
    gateway.kill('SIGINT')
    await stopped
  }
  if(control.listening) await new Promise(done=>control.close(done))
  await rm(base,{recursive:true,force:true})
}
