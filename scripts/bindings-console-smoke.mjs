// Isolated browser exercise. Existing data and the host Docker socket are not needed.
import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { randomBytes } from 'node:crypto'
import { once } from 'node:events'
import { mkdtemp, mkdir, rm } from 'node:fs/promises'
import { createServer, get } from 'node:http'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { setTimeout as sleep } from 'node:timers/promises'
import { chromium } from 'playwright-core'

const host='127.0.0.1', site='shop.example.org'
const base=await mkdtemp(join(tmpdir(),'gp-bindings-'))
const secret=()=>randomBytes(24).toString('hex')
const owner={username:'owner',password:secret(),bootstrapToken:secret()}
const writer={username:'editor',password:secret(),role:'operator'}
const viewer={username:'reader',password:secret(),role:'viewer'}
const servers=[], errors=[]
let gateway,browser,token
async function listen(handler) {
  const server=createServer(handler)
  servers.push(server)
  server.listen(0,host)
  await once(server,'listening')
  return server
}
const close=server=>new Promise(done=>server.close(done))
try {
  const origin=await listen((req,res)=>res.end(req.headers['x-batch'] ?? 'empty'))
  const control=await listen(), listener=await listen()
  const endpoint=host+':'+control.address().port, admin='http://'+endpoint, port=listener.address().port
  const config={
    listeners:[{id:'web',bind:host,port,protocol:'http'}],
    services:[{id:'store',note:'商品服务',protocol:'http',endpoints:[{host,port:origin.address().port}]}],
    policies:[
      {id:'base',corsOrigin:'https://app.example.org'},
      {id:'foreign',corsOrigin:'https://other.example.org'},
      {id:'first',note:'设置标志',requestHeaders:{'x-batch':'one'}},
      {id:'last',requestHeaders:{'x-batch':'two'}},
    ],
    routes:Array.from({length:22},(_,i)=>({
      id:'r'+i,host:site,listenerId:'web',serviceId:'store',action:'proxy',pathPrefix:'/v'+i,
      note:i<2?'订单 '+i:'对照 '+i,policyIds:i===0 || i===2 ? ['base','first'] : ['base'],
    })),
  }
  const request=i=>new Promise((accept,reject)=>{
    const req=get({host,port,path:'/v'+i,headers:{Host:site},agent:false},response=>{
      if (response.statusCode!==200) return reject(Error('bad upstream status '+response.statusCode))
      let body=''
      response.on('data',chunk=>body+=chunk)
      response.on('end',()=>accept(body))
      response.on('error',reject)
    })
    req.on('error',reject)
    req.setTimeout(5000,()=>req.destroy(Error('timeout')))
  })
  const env=Object.fromEntries(Object.entries(process.env).filter(([k])=>!k.startsWith('GATEPINE_')))
  await close(control)
  gateway=spawn(resolve(process.argv[2] ?? 'target/debug/gatepine'),['--data-dir',base,'--admin',endpoint],{
    cwd:base,env:{...env,GATEPINE_BOOTSTRAP_TOKEN:owner.bootstrapToken},stdio:'inherit',
  })
  await once(gateway,'spawn')
  for (let i=0;;i++) {
    assert.ok(i<120 && gateway.exitCode===null && !gateway.signalCode,'gateway unavailable')
    if ((await fetch(admin+'/healthz',{signal:AbortSignal.timeout(1000)}).catch(()=>null))?.ok) break
    await sleep(75)
  }
  async function api(path,body,method=body?'POST':'GET') {
    const result=await fetch(admin+'/admin/v1/'+path,{
      method,signal:AbortSignal.timeout(10000),redirect:'error',
      headers:{'Content-Type':'application/json',...(token && {Authorization:'Bearer '+token})},
      body:body && JSON.stringify(body),
    })
    assert.equal(result.status,200,path+' returned '+result.status)
    return result.json()
  }
  token=(await api('bootstrap',owner)).token
  for (const {username,role,password} of [writer,viewer]) await api('users/'+username,{role,password},'PUT')
  await close(listener)
  await api('publish',{baseRevision:0,config,reason:'初始策略'})
  assert.equal(await request(1),'empty')

  browser=await chromium.launch({executablePath:process.env.CHROMIUM_PATH || undefined})
  const desktop={width:1440,height:950}
  const page=await browser.newPage({viewport:desktop,locale:'zh-CN'})
  page.setDefaultTimeout(15000)
  let previews=0,publishes=0
  page.on('pageerror',e=>errors.push(e.name))
  page.on('dialog',d=>d.accept())
  page.on('request',r=>{
    if (r.url().endsWith('/admin/v1/preview')) previews++
    if (r.url().endsWith('/admin/v1/publish')) publishes++
  })
  const button=(name,root=page)=>root.getByRole('button',{name,exact:true})
  const dialog=page.locator('dialog[open]')
  const checkbox=name=>dialog.getByRole('checkbox',{name,exact:true})
  const begin=button('批量绑定与解绑')
  const save=button('校验并保存到草案',dialog)
  const click=name=>button(name,dialog).click()
  async function closeDialog() {
    await page.keyboard.press('Escape')
    await dialog.waitFor({state:'hidden'})
  }
  async function login(user) {
    await page.locator('input[name=username]').fill(user.username)
    await page.locator('input[name=password]').fill(user.password)
    await page.locator('form button[type=submit]').click()
    await page.locator('nav a[href="#policies"]').click()
    await page.getByText('base',{exact:true}).first().waitFor()
  }
  async function capture(name) {
    for (const width of [320,375,1440]) {
      await page.setViewportSize({width,height:width<400?800:950})
      for (const selector of ['dialog[open]','dialog[open] .op-fields','dialog[open] .list']) {
        assert.ok(await page.locator(selector).evaluate(el=>el.scrollWidth<=el.clientWidth+1 && el.clientWidth<=innerWidth),
          name+' overflows '+selector+' at '+width)
      }
      if (process.env.GATEPINE_SCREENSHOTS) {
        await mkdir(process.env.GATEPINE_SCREENSHOTS,{recursive:true})
        await page.screenshot({path:join(process.env.GATEPINE_SCREENSHOTS,'bindings-'+name+'-'+width+'.png')})
      }
    }
  }
  await page.goto(admin)
  await login(writer)
  await begin.click()
  await checkbox('选择策略 foreign').check()
  await click('选择路由')
  await checkbox('选择路由 r0').check()
  await click('预览变更')
  await dialog.getByText(/跨域规则不同/).waitFor()
  assert.equal(await save.count(),0)
  await closeDialog()
  assert.equal(previews,0)

  await begin.click()
  await checkbox('选择策略 last').check()
  await dialog.getByLabel('批量搜索策略').fill('设置标志')
  await checkbox('选择策略 first').check()
  await click('上移 first')
  await click('选择路由')
  const search=dialog.getByLabel('批量搜索路由')
  await search.fill('商品服务')
  await click('选中本页')
  await dialog.getByText(/已选 20 条路由/).waitFor()
  await click('下一页')
  assert.ok(!await checkbox('选择路由 r20').isChecked())
  await click('清空选择')
  await search.fill('订单')
  await click('选中本页')
  await search.fill('shop.example.org')
  await checkbox('只看已选').check()
  await dialog.getByText(/已选 2 条路由/).waitFor()
  await capture('routes')
  await click('预览变更')
  assert.equal(await dialog.getByText('最终顺序 · base → first → last',{exact:true}).count(),2)
  await dialog.getByText('跳过 · first',{exact:true}).waitFor()
  await dialog.getByText('未选中 1 条',{exact:true}).waitFor()
  await capture('review')
  await save.click()
  await dialog.waitFor({state:'hidden'})
  assert.equal(previews,1)
  assert.equal(publishes,0)
  assert.equal((await api('config')).revision,1)
  assert.equal(await request(1),'empty')
  await button('预览发布').click()
  await dialog.getByLabel('发布说明').fill('核对绑定顺序')
  await click('确认发布')
  await page.locator('.gp-revision').filter({hasText:'v2'}).waitFor()
  assert.equal(publishes,1)
  assert.equal(await request(0),'two')
  assert.equal(await request(1),'two')
  assert.equal(await request(2),'one')
  const live=await api('config')
  assert.deepEqual(live.config.routes[20].policyIds,['base'])

  await begin.click()
  await click('解除绑定')
  await checkbox('选择策略 first').check()
  await checkbox('选择策略 last').check()
  await click('选择路由')
  await checkbox('选择路由 r0').check()
  await click('预览变更')
  await dialog.getByText('最终顺序 · base',{exact:true}).waitFor()
  await save.click()
  await dialog.waitFor({state:'hidden'})
  await button('配置文件').click()
  const draft=JSON.parse(await dialog.getByLabel('配置 JSON').inputValue())
  assert.deepEqual(draft.routes[0].policyIds,['base'])
  assert.deepEqual(draft.routes.slice(1),live.config.routes.slice(1))
  assert.deepEqual(draft.policies,live.config.policies)
  await closeDialog()
  await begin.click()
  await checkbox('选择策略 last').check()
  await click('选择路由')
  await checkbox('选择路由 r0').check()
  await click('预览变更')
  live.config.services[0].note='外部更新'
  await api('publish',{baseRevision:2,config:live.config,reason:'另一成员变更'})
  await save.click()
  await dialog.getByRole('alert').waitFor()
  await closeDialog()
  await button('配置文件').click()
  assert.deepEqual(JSON.parse(await dialog.getByLabel('配置 JSON').inputValue()),draft)
  await closeDialog()
  assert.equal(publishes,1)
  await button('退出登录').click()
  await login(viewer)
  assert.equal(await begin.count(),0)
  assert.deepEqual(errors,[])
  console.log('PASS  UI batch bindings, ordering, shared references, pagination, conflicts, draft isolation, viewer and mobile')
} finally {
  await browser?.close()
  if (gateway?.pid && gateway.exitCode===null && !gateway.signalCode) {
    const stopped=once(gateway,'exit')
    gateway.kill('SIGINT')
    await stopped
  }
  for (const server of servers) if (server.listening) await close(server)
  await rm(base,{recursive:true,force:true})
}
