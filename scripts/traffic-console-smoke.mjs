// node scripts/traffic-console-smoke.mjs [path/to/gatepine]
// Real loopback streams, 503s, window eviction and viewer revocation.
// The last section substitutes a cross-midnight timeline, gRPC results,
// endpoint labels and a 403 after checking the real metrics response.
import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { randomBytes } from 'node:crypto'
import { once } from 'node:events'
import { mkdir, mkdtemp, readFile, rm } from 'node:fs/promises'
import { createServer, get } from 'node:http'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { setTimeout as sleep } from 'node:timers/promises'
import { chromium } from 'playwright-core'

const host = '127.0.0.1', domain = 'traffic.example.org'
const base = await mkdtemp(join(tmpdir(),'gp-traffic-'))
const screenshots = process.env.GATEPINE_SCREENSHOTS
const secret = () => randomBytes(24).toString('hex')
const owner = {username:'admin',password:secret(),bootstrapToken:secret()}
const viewer = {username:'observer',password:secret()}
const desktop = {width:1440,height:960}
const screens = [desktop,{width:375,height:812},{width:320,height:740}]
const servers = [], held = new Map(), errors = []
const minute = time => Math.floor(Date.parse(time)/60000)*60000
const deadline = () => ({signal:AbortSignal.timeout(10000)})
let gateway, browser
async function listen(server) {
  servers.push(server)
  server.listen(0,host)
  await once(server,'listening')
  return server.address().port
}
const close = server => new Promise(done=>server.close(done))
const origin = createServer((req,res)=>{
  if (['/stream','/feed','/infer/first','/infer/second'].includes(req.url)) {
    held.set(req.url,res)
    res.writeHead(200,{'Content-Type':'text/event-stream'})
    return res.write('data: {"choices":[{"delta":{"content":"first"}}]}\n\n')
  }
  if (req.url==='/offline') return res.writeHead(503).end('maintenance')
  res.end('ok')
})

try {
  const plugins = join(base,'plugins')
  await mkdir(plugins,{mode:0o700})
  const port = await listen(origin)
  const pending = createServer(), manager = createServer()
  const listener = await listen(pending), endpoint = host+':'+await listen(manager)
  const admin = 'http://'+endpoint, metricsUrl = admin+'/admin/v1/metrics'
  const env = Object.fromEntries(Object.entries(process.env).filter(([k])=>!k.startsWith('GATEPINE_')))
  await close(manager)
  gateway = spawn(resolve(process.argv[2] || 'target/debug/gatepine'),[
    '--data-dir',join(base,'data'),'--admin',endpoint,
  ],{cwd:base,stdio:'inherit',env:{
    ...env,GATEPINE_BOOTSTRAP_TOKEN:owner.bootstrapToken,GATEPINE_PLUGIN_DIR:plugins,
  }})
  await once(gateway,'spawn')
  for (let i=0; ; i++) {
    if (gateway.exitCode!==null || gateway.signalCode) throw Error('gateway exited before becoming ready')
    if ((await fetch(admin+'/healthz',{signal:AbortSignal.timeout(2000)}).catch(()=>null))?.ok) break
    assert.ok(i<150,'gateway did not become ready')
    await sleep(80)
  }
  let token
  async function api(path,body,method=body?'POST':'GET') {
    const res = await fetch(admin+'/admin/v1/'+path,{
      method,redirect:'error',...deadline(),
      headers:{'Content-Type':'application/json',...(token && {Authorization:'Bearer '+token})},
      body:body && JSON.stringify(body),
    })
    assert.equal(res.status,200,path+' returned '+res.status)
    return res.json()
  }
  token = (await api('bootstrap',owner)).token
  await api('users/'+viewer.username,{role:'viewer',password:viewer.password},'PUT')
  const proxy = {host:domain,listenerId:'http',action:'proxy',serviceId:'ledger',requestId:true}
  const service = {protocol:'http',endpoints:[{host,port,weight:1}]}
  const config = {
    listeners:[{id:'http',bind:host,port:listener,protocol:'http'}],
    services:[{...service,id:'ledger',maxInFlight:1},{...service,id:'feed'},{...service,id:'model',llm:true}],
    routes:[
      {...proxy,id:'orders',pathPrefix:'/'},
      {...proxy,id:'private',pathPrefix:'/private',policyIds:['identity']},
      {...proxy,id:'feed',pathPrefix:'/feed',serviceId:'feed'},
      {...proxy,id:'infer',pathPrefix:'/infer',serviceId:'model'},
    ],
    policies:[{id:'identity',plugin:{id:'offline',report:true}}],
  }
  await close(pending)
  assert.equal((await api('publish',{baseRevision:0,config,reason:'验证分钟样本'})).revision,1)

  async function request(path,status=200,stream=false) {
    const response = await new Promise((accept,reject)=>{
      get({host,port:listener,path,headers:{Host:domain},agent:false,
        signal:AbortSignal.timeout(stream?120000:10000)},accept).on('error',reject)
    })
    assert.equal(response.statusCode,status,path)
    const id = response.headers['x-request-id']
    assert.ok(id,path)
    if (stream) {
      await once(response,'data',deadline())
      return {id,response,path}
    }
    response.resume()
    await once(response,'end',deadline())
    return id
  }
  async function finish({response,path}) {
    const done = once(response,'end',deadline())
    held.get(path).end('data: {"usage":{"prompt_tokens":3,"completion_tokens":1}}\n\ndata: [DONE]\n\n')
    await done
  }
  async function until(predicate) {
    for (let i=0; i<100; i++) {
      const value = await api('metrics')
      if (predicate(value)) return value
      await sleep(50)
    }
    throw Error('metrics did not settle: '+predicate)
  }

  browser = await chromium.launch({executablePath:process.env.CHROMIUM_PATH || undefined})
  const page = await browser.newPage({viewport:desktop,locale:'zh-CN',timezoneId:'Asia/Shanghai',hasTouch:true})
  page.setDefaultTimeout(12000)
  await page.addInitScript(()=>sessionStorage.setItem('gatepine.refresh','60'))
  let polls = 0
  page.on('pageerror',err=>errors.push(err.name))
  page.on('request',req=>{
    if (req.url()===metricsUrl) polls++
    if (req.url().startsWith(metricsUrl+'/')) errors.push('unexpected metrics subresource')
    if (/^https?:/.test(req.url()) && new URL(req.url()).origin!==admin) errors.push('non-loopback request')
  })
  const button = (name,scope=page)=>scope.getByRole('button',{name,exact:true})
  const region = name=>page.getByRole('region',{name,exact:true})
  const chart = page.getByRole('group',{name:'图表指标'})
  const slider = page.getByRole('slider',{name:'按分钟查看流量'})
  const samples = region('分钟错误样本'), snapshot = region('分钟快照')
  const logs = region('访问记录'), rows = logs.locator('table[aria-label=访问日志] tbody tr')
  const llm = region('LLM 推理统计')
  const dialog = page.getByRole('dialog',{name:'请求诊断'})
  const view = button('查看本分钟错误样本',samples)
  const cadence = page.getByLabel('自动刷新间隔')
  const diagnose = (id,status=503)=>button('诊断 '+status+' '+id,logs)
  const absent = scope=>scope.waitFor({state:'detached'})
  const paint = ()=>page.evaluate(()=>new Promise(done=>requestAnimationFrame(()=>requestAnimationFrame(()=>done()))))
  async function login(user) {
    await page.locator('input[name=username]').fill(user.username)
    await page.locator('input[name=password]').fill(user.password)
    await page.locator('form button[type=submit]').click()
    await region('运行指标').or(logs).waitFor()
  }
  async function refresh(status=200,control=button('刷新指标')) {
    const [response] = await Promise.all([page.waitForResponse(metricsUrl),control.click()])
    assert.equal(response.status(),status)
    // Authentication failure resets the session before reading the response
    // body. The login view is the observable end of that transition.
    if (status===401) {
      await page.locator('input[name=username]').waitFor()
      return
    }
    await response.finished()
    await paint()
    if (status===200) return response.json()
  }
  async function navigate(name) {
    if (await button('打开导航').isVisible()) await button('打开导航').click()
    await page.locator('nav a[href="#'+name+'"]').click()
    await (name==='overview'?chart:logs).waitFor()
  }
  async function layout(scope,label) {
    await scope.scrollIntoViewIfNeeded()
    await paint()
    const width = page.viewportSize().width
    assert.ok(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth+1),label+' page '+width)
    assert.ok(await scope.evaluate(el=>el.scrollWidth<=el.clientWidth+1),label+' overflow '+width)
    if (screenshots) {
      await mkdir(screenshots,{recursive:true})
      await page.screenshot({path:join(screenshots,'traffic-'+label+'-'+width+'.png'),animations:'disabled'})
    }
  }
  async function pin(data,start) {
    const delta = (minute(data.series.at(-1).time)-start)/60000
    assert.ok(delta>=0 && delta<=Number(await slider.getAttribute('aria-valuemax')))
    await slider.press('End')
    for (let i=0;i<delta;i++) await slider.press('ArrowLeft')
    await slider.press('Enter')
    await samples.waitFor()
  }
  async function open() {
    const before = polls
    await view.click()
    await snapshot.waitFor()
    assert.equal(page.url(),admin+'/#logs')
    assert.equal(polls,before,'drill-down fetched another metrics sample')
  }
  async function dismiss() {
    await page.keyboard.press('Escape')
    await dialog.waitFor({state:'hidden'})
  }

  // Ordinary in-flight traffic must work without any inference observer.
  const openStream = path=>request(path,200,true)
  const [plain,feed] = await Promise.all(['/stream','/feed'].map(openStream))
  const ordinary = await until(m=>m.active===2 && m.bytesOut>0)
  assert.deepEqual([ordinary.requests,ordinary.http.samples,ordinary.llm?.activeStreams ?? 0],[0,0,0])
  await page.goto(admin+'/#overview')
  await login(viewer)
  const trend = page.getByRole('region',{name:/分钟流量趋势$/})
  const completed = page.getByRole('heading',{name:/^(响应状态|协议分布|访问排行)$/})
  assert.equal(await button('流量',chart).getAttribute('aria-pressed'),'true')
  assert.match(await trend.innerText(),/当前处理中\s*2/)
  assert.equal(await llm.count(),0)
  assert.equal(await completed.count(),0)

  // Only completed requests contribute HTTP latency, errors or access rows.
  const [first,second] = await Promise.all(['/infer/first','/infer/second'].map(openStream))
  const live = await until(m=>m.active===4 && m.llm?.activeStreams===2 && m.bytesOut>ordinary.bytesOut)
  assert.deepEqual([live.requests,live.errors,live.http.samples,live.logs.length,live.llm.requests],[0,0,0,0,0])
  await refresh()
  assert.equal(await button('流量',chart).getAttribute('aria-pressed'),'true')
  assert.match(await trend.innerText(),/当前处理中\s*4/)
  assert.match(await trend.innerText(),/暂无已结束记录/)
  assert.match(await llm.innerText(),/活动流\s*2/)
  const p95 = region('运行指标').locator('article').filter({hasText:'HTTP P95'})
  assert.match(await p95.innerText(),/—/)
  assert.equal(await completed.count(),0)
  for (const screen of screens) {
    await page.setViewportSize(screen)
    await layout(trend,'active')
  }
  await page.setViewportSize(desktop)
  await button('请求量',chart).click()
  held.get(feed.path).write('data: next\n\n')
  await until(m=>m.bytesOut>live.bytesOut)
  const flowing = await refresh()
  assert.equal(flowing.requests,0)
  assert.ok(flowing.bytesOut>live.bytesOut)
  assert.equal(await button('请求量',chart).getAttribute('aria-pressed'),'true')
  const busy = await request('/busy',503), plugin = await request('/private',503)
  await finish(first)
  await until(m=>m.llm.activeStreams===1 && m.llm.completedStreams===1)
  await refresh()
  assert.equal(await completed.count(),3)
  assert.match(await llm.innerText(),/活动流\s*1/)
  assert.match(await llm.innerText(),/按已结束请求统计/)
  second.response.destroy()
  await finish(plain)
  await finish(feed)
  await until(m=>m.active===0)
  const upstream = await request('/offline',503)
  const actual = await refresh()
  assert.deepEqual([actual.requests,actual.errors,actual.logs.length],[7,4,7])
  assert.deepEqual([actual.llm.completedStreams,actual.llm.cancelledStreams,actual.llm.failedStreams],[1,1,0])
  const row = id=>actual.logs.find(log=>log.requestId===id)
  for (const [id,reason] of [[busy,'service_busy'],[plugin,'plugin_unavailable'],[upstream,'upstream'],[second.id,'cancelled']]) {
    assert.equal(row(id)?.reason,reason)
  }
  assert.equal(row(second.id).status,499)
  assert.equal(row(upstream).upstream,host+':'+port)
  for (const point of actual.series) {
    const group = actual.logs.filter(log=>minute(log.time)===minute(point.time))
    assert.equal(point.requests,group.length)
    assert.equal(point.errors,group.filter(log=>log.status>=400).length)
  }

  // Use completion timestamps from the server even if a wall-clock minute
  // rolled over between requests. Rotate the real window with the modal open.
  const start = minute(row(upstream).time)
  const expected = actual.logs.filter(log=>minute(log.time)===start && log.status>=400)
  await pin(actual,start)
  await open()
  assert.equal(await rows.count(),expected.length)
  await cadence.selectOption('5')
  await diagnose(upstream).click()
  assert.match(await dialog.innerText(),/上游返回了该错误/)
  let latest
  for (let i=0;i<101;i++) latest = await request('/recent')
  const rotated = await page.waitForResponse(async r=>r.url()===metricsUrl && r.ok() &&
    (await r.json()).logs[0]?.requestId===latest,{timeout:15000})
  assert.equal((await rotated.json()).logs.length,100)
  await paint()
  assert.ok((await dialog.innerText()).includes(upstream))
  await dismiss()
  await cadence.selectOption('60')
  await diagnose(upstream).waitFor()
  const download = page.waitForEvent('download')
  await button('导出 JSON',logs).click()
  const file = await download
  assert.deepEqual(JSON.parse(await readFile(await file.path(),'utf8')),expected)
  await file.delete()
  await button('恢复刷新',logs).click()
  await absent(snapshot)
  assert.equal(await rows.count(),0)
  assert.equal(await logs.getByLabel('按状态码筛选').inputValue(),'error')
  await button('清除筛选',logs).click()
  assert.equal(await rows.count(),100)
  await button('暂停刷新',logs).click()
  const recent = await request('/recent')
  const evicted = await refresh()
  assert.equal(await diagnose(recent,200).count(),0)
  await button('恢复刷新',logs).click()
  await diagnose(recent,200).waitFor()
  await navigate('overview')
  await pin(evicted,start)
  assert.match(await samples.innerText(),/最近 100 条未保留本分钟错误/)
  assert.equal(await view.count(),0)
  await slider.press('Escape')
  await absent(samples)

  // UTC timestamps, displayed in Shanghai. The selected minute starts at
  // 23:59, includes +59999ms and excludes a matching 503 at midnight. Use
  // labels only for the privileged port, its longer prefix match and IPv6.
  const focus = Date.parse('2026-12-31T15:59:00.000Z')
  const at = offset=>new Date(focus+offset).toISOString()
  const short = host+':80', longer = host+':8080'
  const ipv6 = '[2001:db8:aaaa:bbbb:cccc:dddd:eeee:ffff]:65535'
  const rpc = secret().slice(0,32), next = secret().slice(0,32)
  const controlled = [
    ...evicted.logs.slice(0,93).map((entry,i)=>({...entry,time:at(60999-i)})),
    {...row(upstream),time:at(60000),upstream:short,requestId:next},
    {...row(upstream),time:at(59999),upstream:longer,requestId:rpc,status:200,grpcStatus:'14'},
    {...row(upstream),time:at(54000),upstream:ipv6,requestId:undefined,service:'feed',grpcStatus:'14'},
    {...row(plain.id),time:at(32000),upstream:short},
    {...row(plugin),time:at(24000)},
    {...row(busy),time:at(12000)},
    {...row(upstream),time:at(0),upstream:short},
  ]
  assert.equal(controlled.length,100)
  function point(offset) {
    const [requests,errors] = ({'-1':[1,1],0:[18,17],1:[94,1]})[offset] ?? [0,0]
    return {time:at(offset*60000),requests,errors,bytesIn:0,bytesOut:requests*10,
      p95Ms:0,httpSamples:requests,httpP95Ms:0}
  }
  let mode = 'center'
  await page.route(metricsUrl,async route=>{
    if (mode==='live') return route.continue()
    const response = await route.fetch()
    if (!response.ok()) return route.fulfill({response})
    if (mode==='denied') return route.fulfill({status:403,json:{error:'无法读取指标'}})
    const data = await response.json()
    const shift = mode==='shifted'?1:0
    await route.fulfill({response,json:{
      ...data,startedAt:at(-120000),uptimeSeconds:data.uptimeSeconds+300,
      series:Array.from({length:5},(_,i)=>point(i-2+shift)),logs:controlled,
      requests:113,errors:19,
      http:{...data.http,avgMs:83.66,p50Ms:0.25,p90Ms:0.5,p95Ms:225000.55,p99Ms:318440.42},
    }})
  })
  const choose = address=>button('筛选上游地址 '+address,logs)
  const remove = address=>button('移除上游地址 '+address,logs)
  const focused = locator=>locator.evaluate(el=>el===document.activeElement)
  async function noPersistence() {
    assert.equal(await page.evaluate(labels=>{
      const saved = JSON.stringify([location.href,history.state,localStorage,sessionStorage])
      return labels.some(value=>saved.includes(value))
    },[upstream,plugin,busy,rpc,short,ipv6,at(0)]),false,'temporary sample was persisted')
  }
  for (const screen of screens) {
    await page.setViewportSize(screen)
    if (await logs.isVisible()) await navigate('overview')
    mode = 'center'
    await refresh()
    const before = polls
    if (screen===desktop) {
      await slider.press('End')
      await slider.press('Enter')
      assert.match(await samples.innerText(),/截至本次采样/)
      assert.equal(await view.count(),0)
      await slider.press('Escape')
      await slider.press('Home')
      await slider.press('ArrowRight')
      await slider.press('ArrowRight')
      await slider.press('Space')
      await page.keyboard.press('Tab')
      assert.ok(await focused(view),'Tab must reach the retained sample action')
      await page.keyboard.press('Escape')
      await absent(samples)
      assert.ok(await focused(slider),'Escape must return focus to the chart')
      await slider.click()
    } else await slider.tap()
    assert.equal(await slider.getAttribute('aria-valuenow'),'2')
    assert.match(await samples.innerText(),/错误 17 次/)
    assert.match(await samples.innerText(),/留存 5 条/)
    const latency=page.locator('.latency .times')
    await latency.waitFor()
    assert.match(await region('运行指标').innerText(),/3\.75\s*min/)
    assert.match(await latency.innerText(),/318,440\.42/)
    assert.ok(await latency.evaluate(el=>el.scrollWidth<=el.clientWidth+1 &&
      [...el.querySelectorAll('strong')].every(n=>n.clientHeight<=parseFloat(getComputedStyle(n).lineHeight)+1)))
    await layout(samples,'pinned')
    assert.equal(polls,before,'pinning a point triggered a metrics request')
    mode = 'shifted'
    await refresh()
    assert.equal(await slider.getAttribute('aria-valuenow'),'1')
    assert.match(await slider.getAttribute('aria-valuetext'),/23:59/)
    await open()
    assert.equal(await snapshot.locator('time').getAttribute('datetime'),at(0))
    // The locale may put the time zone before or after the time.
    const localTime=await snapshot.locator('time').innerText()
    assert.match(localTime,/12\/31/)
    assert.match(localTime,/23:59/)
    assert.match(localTime,/GMT\+8\b/)
    assert.match(await snapshot.innerText(),/留存错误 5 \/ 17/)
    assert.equal(await rows.count(),5)
    assert.equal(await diagnose(next).count(),0)
    assert.equal(await diagnose(plain.id,200).count(),0)
    await diagnose(rpc,200).waitFor()
    await layout(logs,'snapshot')
    if (screen===desktop) {
      for (const [id,description] of [[busy,/在途名额已满/],[plugin,/插件不可用/],[upstream,/上游返回了该错误/]]) {
        await diagnose(id).click()
        const text = await dialog.innerText()
        assert.match(text,description)
        assert.ok(text.includes(id) && text.includes('v1'))
        await dismiss()
      }
      await button('错误 5',logs).click()
      assert.equal(await rows.count(),6)
      await diagnose(plain.id,200).waitFor()
      await button('错误 5',logs).click()
    }
    assert.equal(await choose('-').count(),0)
    await choose(ipv6).click()
    assert.equal(await rows.count(),1)
    await layout(remove(ipv6),'ipv6')
    await logs.getByRole('button',{name:/^诊断 503 /}).click()
    assert.ok((await dialog.innerText()).includes(ipv6))
    assert.match(await dialog.innerText(),/未记录/)
    await dismiss()
    await remove(ipv6).click()
    const cause = rows.filter({has:button('诊断 503 '+upstream)})
    await button('ledger',cause).click()
    await button('v1',cause).click()
    await choose(short).click()
    assert.equal(await rows.count(),1,'port 80 must not match port 8080')
    await diagnose(upstream).click()
    assert.ok((await dialog.innerText()).includes(short))
    await layout(dialog,'diagnosis')
    await dismiss()
    await noPersistence()
    await remove(short).click()
    await choose(longer).click()
    assert.equal(await rows.count(),1)
    await diagnose(rpc,200).click()
    assert.match(await dialog.innerText(),/gRPC 14/)
    await dismiss()
    if (screen===desktop) {
      await logs.getByLabel('按处理原因筛选').selectOption('upstream')
      await logs.getByLabel('按 gRPC 状态筛选').selectOption('14')
      await diagnose(rpc,200).waitFor()
      await remove(longer).click()
      assert.equal(await rows.count(),1)
      await logs.getByLabel('按 gRPC 状态筛选').selectOption('')
      await choose(short).click()
      await button('移除分钟筛选',logs).click()
      await absent(snapshot)
      assert.equal(await rows.count(),2)
      await diagnose(next).waitFor()
      await diagnose(upstream).waitFor()
      for (const [field,value] of [['按命中服务筛选','ledger'],['按配置版本筛选','1'],
        ['按状态码筛选','error'],['按处理原因筛选','upstream']]) {
        assert.equal(await logs.getByLabel(field).inputValue(),value)
      }
    } else if (screen.width===375) {
      await button('移除分钟筛选',logs).click()
      await absent(snapshot)
      await remove(longer).waitFor()
    }
    await button('清除筛选',logs).click()
    await absent(snapshot)
    assert.equal(await logs.getByRole('button',{name:/^移除上游地址 /}).count(),0)
    assert.equal(await rows.count(),100)
    assert.equal(polls,before+1,'only the explicit refresh should poll')
  }

  await page.setViewportSize(desktop)
  async function reopen() {
    await navigate('overview')
    mode = 'center'
    await refresh()
    await slider.click()
    await open()
    await diagnose(upstream).waitFor()
  }
  await reopen()
  await navigate('overview')
  await page.goBack()
  await logs.waitFor()
  assert.equal(await snapshot.count(),0)
  assert.equal(await rows.count(),100)
  await reopen()
  mode = 'live' // Replace the synthetic process identity with the real one.
  await refresh()
  await absent(snapshot)
  assert.equal(await diagnose(upstream).count(),0)
  await diagnose(recent,200).waitFor()
  await reopen()
  mode = 'denied'
  await refresh(403)
  await page.getByText(/无法获取运行指标/).waitFor()
  await absent(logs)
  await noPersistence()
  mode = 'center'
  await refresh(200,button('重试'))
  await logs.waitFor()
  assert.equal(await snapshot.count(),0)
  assert.equal(await rows.count(),100)

  // A real account transition must not inherit the viewer's cached sample.
  await reopen()
  mode = 'live'
  await api('users/'+viewer.username,{role:'viewer',disabled:true},'PUT')
  await refresh(401)
  await page.locator('input[name=username]').waitFor()
  await absent(logs)
  await noPersistence()
  await login(owner)
  if (!await logs.isVisible()) await navigate('logs')
  assert.equal(await snapshot.count(),0)
  assert.equal(await diagnose(upstream).count(),0)
  await diagnose(recent,200).waitFor()
  assert.deepEqual(errors,[])
  console.log('PASS  UI live SSE, 503s, 101-row rotation, viewer revocation and controlled minute/port/403 cases at 1440/375/320')
} finally {
  for (const res of held.values()) if (!res.writableEnded) res.end()
  await browser?.close()
  if (gateway?.pid && gateway.exitCode===null && !gateway.signalCode) {
    const exit = once(gateway,'exit')
    gateway.kill('SIGINT')
    const timer = setTimeout(()=>gateway.kill('SIGKILL'),5000)
    await exit
    clearTimeout(timer)
  }
  for (const server of servers) if (server.listening) {
    server.closeAllConnections()
    await close(server)
  }
  await rm(base,{recursive:true,force:true})
}
