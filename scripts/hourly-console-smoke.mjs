// Start isolated gateways on loopback with archiving off and on. Check real
// persisted data first, then substitute hourly responses for multi-day UI cases.
import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { randomBytes } from 'node:crypto'
import { once } from 'node:events'
import { mkdir, mkdtemp, rm } from 'node:fs/promises'
import { createServer } from 'node:net'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { setTimeout as sleep } from 'node:timers/promises'
import { chromium } from 'playwright-core'

const base = await mkdtemp(join(tmpdir(),'gatepine-hourly-ui-'))
const host = '127.0.0.1'
const secret = () => randomBytes(24).toString('hex')
const owner = {username:'admin',password:secret(),bootstrapToken:secret()}
const viewer = {username:'viewer',password:secret(),role:'viewer'}
const path = '/admin/v1/metrics/hourly'
const screen = {width:1440,height:930}
const errors = []
let browser, gateway, admin
const deadline = () => ({signal:AbortSignal.timeout(12000)})
const request = url => new URL(url).pathname===path

async function start(hours) {
  const port = createServer()
  port.listen(0,host)
  await once(port,'listening',deadline())
  const endpoint = host+':'+port.address().port
  admin = 'http://'+endpoint
  await new Promise(done=>port.close(done))
  const env = Object.fromEntries(Object.entries(process.env).filter(([k])=>!k.startsWith('GATEPINE_')))
  if (hours) env.GATEPINE_METRICS_HISTORY_HOURS=String(hours)
  gateway = spawn(resolve(process.argv[2] || 'target/debug/gatepine'),
    ['--admin',endpoint,'--data-dir',join(base,'data')],{
      cwd:base,stdio:'inherit',env:{...env,GATEPINE_BOOTSTRAP_TOKEN:owner.bootstrapToken},
    })
  await once(gateway,'spawn',deadline())
  for(let i=0;;i++) {
    assert.ok(i<150 && gateway.exitCode===null && !gateway.signalCode,'gateway did not start')
    if ((await fetch(admin+'/healthz',deadline()).catch(()=>null))?.ok) return
    await sleep(75)
  }
}
async function stop() {
  if(gateway?.pid && gateway.exitCode===null && !gateway.signalCode) {
    const stopped=once(gateway,'exit',deadline())
    gateway.kill('SIGINT')
    try { await stopped } catch (err) { gateway.kill('SIGKILL'); throw err }
  }
}
async function api(resource,body,token) {
  const response=await fetch(admin+'/admin/v1/'+resource,{
    method:token?'PUT':'POST',redirect:'error',...deadline(),
    headers:{'Content-Type':'application/json',...(token && {Authorization:'Bearer '+token})},
    body:JSON.stringify(body),
  })
  assert.equal(response.status,200,resource)
  return response.json()
}
const button=(page,name)=>page.getByRole('button',{name,exact:true})
async function downloadHours(page,hours) {
  const [file]=await Promise.all([page.waitForEvent('download'),button(page,'导出 CSV').click()])
  assert.equal(file.suggestedFilename(),'gatepine-hourly-20270101T060000Z-'+hours+'h.csv')
  const chunks=[]
  for await (const chunk of await file.createReadStream()) chunks.push(chunk)
  await file.delete()
  const csv=Buffer.concat(chunks).toString('utf8')
  assert.doesNotMatch(csv,/private|localhost|route|instance|host|username/i)
  const [header,...rows]=csv.trimEnd().split('\r\n')
  assert.equal(header,'timeUtc,currentHour,state,observedMinutes,completeMinutes,requests,errors,bytesIn,bytesOut,httpSamples,httpAvgMs,httpP95Ms,httpP99Ms')
  assert.equal(rows.length,hours)
  assert.ok(rows.every(row=>row.split(',').length===13))
  return rows
}
async function login(page,user) {
  await page.locator('input[name=username]').fill(user.username)
  await page.locator('input[name=password]').fill(user.password)
  await page.locator('form button[type=submit]').click()
  await page.getByRole('region',{name:'运行指标',exact:true}).waitFor()
}
function fixture(hours,mode,retentionHours) {
  const end=Date.UTC(2027,0,1,6)
  return {
    enabled:true,retentionHours,status:mode==='degraded'?'degraded':mode==='starting'?'starting':'ready',instance:'private',
    updatedAt:mode==='starting'?null:new Date(end+28*60000).toISOString(),
    writeFailures:mode==='degraded'?5:0,droppedMinutes:0,clockSkews:0,
    series:Array.from({length:mode==='starting'?0:hours},(_,i)=>{
      const age=hours-1-i
      const time=new Date(end-age*3600000).toISOString()
      if (mode==='empty' || [2,3,4,16].includes(age))
        return {time,state:'missing',observedMinutes:0,completeMinutes:0,summary:null}
      const requests=age===5?0:Math.round(9800+3000*Math.cos(age/2)+2400*Math.cos(age))
      const samples=mode==='tcp'?0:requests
      const summary={
        requests,errors:age===5?0:age===1?1547:24,bytesIn:requests*420,bytesOut:requests*4310,
        httpSamples:samples,httpAvgMs:samples?4:null,route:'private',
        httpP95Ms:samples?age%20+8:null,httpP99Ms:samples?age%20+18:null,
      }
      return {time,state:age?'complete':'partial',observedMinutes:age?60:26,completeMinutes:age?60:24,summary}
    }),
  }
}

// Keep real instance identity and permissions. Exercise independent
// dashboard counters without needing external model calls or plugins.
async function sampleDashboard(page) {
  const links=page.getByRole('group',{name:'概览快捷入口'})
  assert.equal(await links.count(),0)
  await page.route('**/admin/v1/metrics',async route=>{
    const response=await route.fetch()
    const m=await response.json()
    const log={time:'2027-01-01T06:28:00.000Z',route:'orders',method:'GET',durationMs:18}
    await route.fulfill({response,json:{
      ...m,rssBytes:32*1024*1024,requests:3,errors:2,
      statusCodes:{success:2,redirect:0,clientError:0,serverError:1,other:0},
      logs:[{...log,status:503,reason:'plugin_unavailable'},{...log,status:200,grpcStatus:'14'},{...log,status:200}],
      sessions:[{protocol:'TCP',active:2,completed:0,avgMs:0,p95Ms:0}],
      grpc:{requests:1,errors:1,statuses:[{status:'14',requests:1}]},
      protocols:[{name:'HTTP',requests:3}],
      health:[{service:'ledger',endpoint:'localhost:8080',healthy:false},
        {service:'checkout',endpoint:'localhost:8081',healthy:false,drain:true}],
      plugins:{concurrencyLimit:64,inFlight:2,reportCapacity:256,reportPending:4,reportFailed:1,reportAcknowledged:2,
        allowed:11,denied:2,busy:0,unavailable:1,reportRetries:0},
      llm:{requests:0,errors:0,bytesIn:0,bytesOut:20,inputTokens:0,outputTokens:0,streams:0,
        activeStreams:3,peakStreams:5,firstByteMs:null,usageSamples:0,services:[]},
    }})
  })
  await button(page,'刷新指标').click()
  await links.waitFor()
  assert.equal(await links.getByRole('button').count(),6)
  for (const viewport of [screen,{width:320,height:740}]) {
    await page.setViewportSize(viewport)
    await page.evaluate(()=>window.scrollTo(0,0))
    assert.ok(await links.evaluate(el=>el.getBoundingClientRect().bottom<=innerHeight &&
      el.scrollWidth<=el.clientWidth+1 && [...el.querySelectorAll('button')].every(b=>b.scrollWidth<=b.clientWidth+1)))
    if (process.env.GATEPINE_SCREENSHOTS)
      await page.screenshot({path:join(process.env.GATEPINE_SCREENSHOTS,'dashboard-'+viewport.width+'.png'),animations:'disabled'})
  }
  for (const [prefix,name] of [
    ['查看当前已摘除的上游节点 1','上游节点'],['查看插件启动以来的报告失败 1','插件运行'],
    ['按协议查看活跃会话 2','会话时长'],['查看全部 LLM 服务的活动流 3','LLM 推理统计'],
    ['查看网关进程常驻内存 32 MiB','网关进程'],
  ]) {
    await button(links,prefix).click()
    const target=page.getByRole('region',{name,exact:true})
    assert.ok(await target.evaluate(el=>el===document.activeElement && el.getBoundingClientRect().top>=55),name)
  }
  assert.equal(await page.getByRole('region',{name:'插件运行'}).locator('details[open]').count(),1)
  await page.setViewportSize(screen)
  await button(links,'查看最近 100 条访问记录中的错误 2').click()
  const logs=page.getByRole('region',{name:'访问记录'})
  assert.equal(await logs.getByLabel('按状态码筛选').inputValue(),'error')
  assert.equal(await logs.locator('tbody tr').count(),2)
}

try {
  await start(0)
  const session=await api('bootstrap',owner)
  await api('users/'+viewer.username,{password:viewer.password,role:viewer.role},session.token)
  browser=await chromium.launch({executablePath:process.env.CHROMIUM_PATH || undefined})
  let requests=0
  async function open() {
    const page=await browser.newPage({viewport:screen,locale:'zh-CN',timezoneId:'Asia/Shanghai'})
    page.setDefaultTimeout(12000)
    page.on('pageerror',err=>errors.push(err.name))
    page.on('request',r=>{ if(request(r.url()))requests++ })
    await page.addInitScript(()=>sessionStorage.setItem('gatepine.refresh','60'))
    await page.goto(admin)
    await login(page,owner)
    return page
  }
  const inactive=await open()
  assert.equal(await button(inactive,'小时历史').count(),0)
  assert.equal(await button(inactive,'时段对比').count(),0)
  assert.equal(await button(inactive,'导出 CSV').count(),0)
  assert.equal(requests,0)
  await inactive.close()
  await stop()
  // Graceful exit saves a real partial observation, even when idle.
  await start(744)
  await stop()
  await start(744)
  const page=await open()
  const tab=name=>button(page,name)
  const history=page.getByRole('region',{name:'小时历史',exact:true})
  const slider=history.getByRole('slider')
  const range=history.getByLabel('历史时间范围')
  const refresh=()=>tab('刷新历史').click()
  const compare=()=>tab('时段对比').click()
  const comparison=history.getByRole('region',{name:'时段对比'})
  const download=tab('导出 CSV')
  const width=async (label,viewport)=>{
    await page.setViewportSize(viewport)
    await page.evaluate(()=>window.scrollTo(0,0))
    for (const scope of [page.locator('html'),history,history.locator('.trend')]) {
      assert.ok(await scope.evaluate(el=>el.scrollWidth<=el.clientWidth+1),label+' overflow')
    }
    assert.ok(await history.locator('.controls button,.comparison,th,td').evaluateAll(items=>
      items.every(el=>el.scrollWidth<=el.clientWidth+1)),label+' controls or comparison overflow')
    assert.ok(await history.locator('.plot .tick').evaluateAll(labels =>
      labels.length>1 && labels.every(el=>el.offsetHeight<parseFloat(getComputedStyle(el).lineHeight)*2.2)),
      label+' hour labels should stay on two lines')
    if (process.env.GATEPINE_SCREENSHOTS) {
      await mkdir(process.env.GATEPINE_SCREENSHOTS,{recursive:true})
      await page.screenshot({path:join(process.env.GATEPINE_SCREENSHOTS,'hourly-'+label+'.png'),animations:'disabled',fullPage:true})
    }
  }
  assert.equal(requests,0)
  const real=page.waitForResponse(r=>request(r.url()))
  await tab('小时历史').click()
  const snapshot=await (await real).json()
  assert.equal(snapshot.series.length,24)
  assert.ok(snapshot.series.some(row=>row.summary?.requests===0))
  await slider.waitFor()
  assert.equal(await range.inputValue(),'24')
  assert.equal(await history.locator('.cards b').first().textContent(),'0')
  assert.equal(requests,1)
  let mode='normal',release,retention=744
  await page.route('**/admin/v1/metrics/hourly?*',async route=>{
    const hours=Number(new URL(route.request().url()).searchParams.get('hours'))
    const response=mode
    if(response==='fail') return route.fulfill({status:503,json:{error:'unavailable'}})
    if(response==='delayed' || response==='expired') await new Promise(done=>{ release=done })
    if(response==='expired') return route.fulfill({status:401,json:{error:'expired'}})
    return route.fulfill({json:fixture(hours,response,retention)})
  })
  await refresh()
  await history.getByText('2027-01-01 06:00 UTC').waitFor()
  await history.getByText('最后快照 2027-01-01 06:28 UTC').waitFor()
  assert.match(await slider.getAttribute('aria-valuetext'),/当前小时.*观察 26 分钟，完整 24 分钟/)
  assert.equal(await history.locator('.plot svg path[stroke]').count(),6)
  const maxTick=()=>history.locator('.plot .rule span').first().textContent()
  assert.equal(await maxTick(),'16,000')
  await width('desktop',screen)
  await width('mobile',{width:375,height:810})
  await width('compact',{width:320,height:740})
  const beforeComparison=requests
  const selectedRequests=await history.locator('.cards b').first().textContent()
  await Promise.all([page.waitForResponse(r=>request(r.url()) && r.url().endsWith('hours=49')),compare()])
  await comparison.getByText('可比 20 / 24 组').waitFor()
  assert.equal(await slider.getAttribute('aria-valuemax'),'24')
  assert.equal(await history.locator('.cards b').first().textContent(),selectedRequests)
  assert.equal(await comparison.locator('tbody tr').count(),4)
  await width('comparison',screen)
  await width('compact-comparison',{width:320,height:740})
  const csv=await downloadHours(page,24)
  assert.match(csv[0],/^2026-12-31T07:00:00Z,0,complete,60,60,/)
  assert.equal(csv.at(-4),'2027-01-01T03:00:00Z,0,missing,0,0,,,,,,,,')
  assert.match(csv.at(-1),/^2027-01-01T06:00:00Z,1,partial,26,24,/)
  await compare()
  await compare()
  await comparison.getByText('可比 20 / 24 组').waitFor()
  await compare()
  assert.equal(requests,beforeComparison+1)
  const beforeSelection=requests
  await tab('只看错误').click()
  assert.equal(await tab('只看错误').getAttribute('aria-pressed'),'true')
  assert.equal(await maxTick(),'1,600')
  assert.equal(await history.locator('.plot svg path[stroke]').count(),3)
  assert.doesNotMatch(await slider.getAttribute('aria-valuetext'),/请求/)
  assert.match(await slider.getAttribute('aria-valuetext'),/错误 24/)
  await width('compact-errors',{width:320,height:740})
  await tab('上一小时').click()
  assert.match(await slider.getAttribute('aria-valuetext'),/错误 1,547/)
  await slider.press('ArrowLeft')
  assert.match(await slider.getAttribute('aria-valuetext'),/缺口.*错误 —/)
  await tab('对比').click()
  assert.equal(await maxTick(),'16,000')
  await tab('只看请求').click()
  assert.doesNotMatch(await slider.getAttribute('aria-valuetext'),/错误/)
  await slider.press('Home')
  assert.equal(await slider.getAttribute('aria-valuenow'),'1')
  await slider.press('End')
  await tab('流量').click()
  assert.equal(await tab('对比').getAttribute('aria-pressed'),'true')
  await tab('只看出站').click()
  assert.match(await slider.getAttribute('aria-valuetext'),/出站.* B/)
  assert.doesNotMatch(await slider.getAttribute('aria-valuetext'),/入站/)
  await tab('HTTP 延迟').click()
  assert.match(await slider.getAttribute('aria-valuetext'),/P95 8 ms/)
  await tab('只看P99').click()
  assert.match(await slider.getAttribute('aria-valuetext'),/P99 18 ms/)
  assert.equal(requests,beforeSelection)
  mode='degraded'
  await refresh()
  await history.getByText(/失败 5 次/).waitFor()
  assert.equal(await tab('只看P99').getAttribute('aria-pressed'),'true')
  mode='fail'
  await refresh()
  await history.getByRole('alert').filter({hasText:'仍显示上次查询的快照'}).waitFor()
  assert.ok(await download.isDisabled())
  await range.selectOption('168')
  await history.getByRole('alert').filter({hasText:'查询失败。请刷新历史'}).waitFor()
  assert.equal(await slider.count(),0)
  mode='starting'
  await refresh()
  await history.getByText('正在加载本机历史').waitFor()
  const beforeStarting=requests
  await compare()
  await comparison.getByText('尚无可供对比的小时快照。').waitFor()
  assert.ok(await download.isDisabled())
  await compare()
  assert.equal(requests,beforeStarting)
  mode='empty'
  await refresh()
  await history.getByText('暂无已保存的小时记录').waitFor()
  const beforeEmpty=requests
  await compare()
  await comparison.getByText('没有双方均完整的小时，暂无法比较。').waitFor()
  assert.equal(await comparison.getByRole('table').count(),0)
  assert.equal((await downloadHours(page,168)).at(-1),'2027-01-01T06:00:00Z,1,missing,0,0,,,,,,,,')
  await compare()
  assert.equal(requests,beforeEmpty)
  mode='tcp'
  await refresh()
  await tab('HTTP 延迟').click()
  await history.getByText('暂无 HTTP 耗时样本').waitFor()
  mode='delayed'
  const oldPage=page.waitForResponse(r=>request(r.url()) && r.url().endsWith('hours=168'))
  await refresh()
  for(let i=0;!release;i++) { assert.ok(i<100,'missing delayed request'); await sleep(20) }
  assert.ok(await download.isDisabled())
  mode='normal'
  await range.selectOption('744')
  await page.locator('[role=slider][aria-valuemax="744"]').waitFor()
  release()
  await oldPage
  await page.waitForLoadState('networkidle')
  assert.equal(await slider.getAttribute('aria-valuemax'),'744')
  await slider.press('PageDown')
  assert.equal(await slider.getAttribute('aria-valuenow'),'720')
  await page.setViewportSize(screen)
  await tab('实时概览').click()
  const before=requests
  await Promise.all([page.waitForResponse(r=>r.url().endsWith('/metrics')),tab('刷新指标').click()])
  assert.equal(requests,before)
  // A delayed 401 belonging to the old admin must not invalidate a later
  // viewer login, nor replace any of the viewer's history.
  mode='expired'
  release=undefined
  const expired=page.waitForResponse(r=>request(r.url()) && r.status()===401)
  await tab('小时历史').click()
  for(let i=0;!release;i++) { assert.ok(i<100,'missing stale request'); await sleep(20) }
  await tab('退出登录').click()
  // Simulate a shorter archive for the next login. Retention includes the
  // open hour, so 48 rows cannot cover two full days.
  retention=48
  await page.route('**/admin/v1/metrics',async route=>{
    const response=await route.fetch()
    const json=await response.json()
    json.hourly.retentionHours=retention
    await route.fulfill({response,json})
  })
  await login(page,viewer)
  assert.equal(requests,before+1)
  assert.equal(await history.count(),0)
  mode='normal'
  await tab('小时历史').click()
  await page.locator('[role=slider][aria-valuemax="24"]').waitFor()
  release()
  await expired
  await page.waitForLoadState('networkidle')
  assert.equal(await slider.getAttribute('aria-valuemax'),'24')
  assert.equal(await history.getByRole('alert').count(),0)
  const beforeShort=requests
  await compare()
  await comparison.getByText(/当前保留 48 小时.*49 小时/).waitFor()
  assert.equal(await comparison.getByRole('table').count(),0)
  await downloadHours(page,24)
  assert.equal(requests,beforeShort)
  await tab('实时概览').click()
  await page.unroute('**/admin/v1/metrics')
  await sampleDashboard(page)
  assert.deepEqual(errors,[])
  console.log('PASS  hourly opt-in and graceful restart, UTC gaps, paired days, scoped CSV, single-series scale, stale queries, dashboard links, viewer and mobile layout')
} finally {
  await browser?.close()
  await stop()
  await rm(base,{recursive:true,force:true})
}
