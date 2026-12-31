// Publish a throwaway HTTPS listener. Read the generated text as data only.
// No shell, Certbot process, clipboard writes or external ACME requests.
import assert from 'node:assert/strict'
import { execFileSync, spawn } from 'node:child_process'
import { randomBytes } from 'node:crypto'
import { once } from 'node:events'
import { mkdir, mkdtemp, rm } from 'node:fs/promises'
import { createServer } from 'node:http'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { setTimeout as sleep } from 'node:timers/promises'
import { fileURLToPath } from 'node:url'
import { chromium } from 'playwright-core'

const host = '127.0.0.1', desktop = {width:1440,height:950}
const secret = () => randomBytes(24).toString('hex')
const owner = {username:'owner',password:secret(),bootstrapToken:secret()}
const base = await mkdtemp(join(tmpdir(),'gatepine-renewal-ui-'))
const shots = process.env.GATEPINE_SCREENSHOTS, scripts = fileURLToPath(new URL('.',import.meta.url))
const env = Object.fromEntries(Object.entries(process.env).filter(([k])=>!k.startsWith('GATEPINE_')))
const servers = [], errors = []
let gateway, browser, token
const deadline = () => ({signal:AbortSignal.timeout(12000)})
async function reserve() {
  const server = createServer()
  servers.push(server)
  server.listen(0,host)
  await once(server,'listening',deadline())
  return server
}
const close = server => new Promise(done=>server.close(done))
const python = (program,input) => JSON.parse(execFileSync('python3',['-IB','-c',program,scripts,base],
  {cwd:base,env,input,encoding:'utf8',timeout:60000}))
const makeCert = String.raw`
import json, sys
from pathlib import Path
sys.path.insert(0, sys.argv[1])
from smoke import make_cert
print(json.dumps(make_cert(Path(sys.argv[2]), "openssl")[2]))
`
const parseCommand = String.raw`
import json, shlex, sys
sys.path.insert(0, sys.argv[1])
import renew
words = shlex.split(sys.stdin.read().replace("\\\n", ""))
if words[:2] != ["python3", "scripts/renew.py"]:
    raise ValueError("unexpected renewal command")
args = renew.parser().parse_args(words[2:])
if not args.watch or not args.apply or not args.token_file:
    raise ValueError("missing watch arguments")
args.apply = args.watch = False
renew.settings(args)
argv = [] if args.source == "pem" else renew.certbot_command(args)
print(json.dumps(dict(vars(args), argv=argv), default=str))
`

try {
  if (shots) await mkdir(shots,{recursive:true})
  const pem = python(makeCert)
  const control = await reserve(), site = await reserve()
  const port = site.address().port, endpoint = host+':'+control.address().port, admin = 'http://'+endpoint
  await close(control)
  gateway = spawn(resolve(process.argv[2] || 'target/debug/gatepine'),['--data-dir',base,'--admin',endpoint],{
    cwd:base,stdio:'ignore',env:{...env,GATEPINE_BOOTSTRAP_TOKEN:owner.bootstrapToken},
  })
  await once(gateway,'spawn',deadline())
  for (let i=0; ; i++) {
    assert.ok(i<120 && gateway.exitCode===null && !gateway.signalCode,'gateway unavailable')
    const health = await fetch(admin+'/healthz',{redirect:'error',signal:AbortSignal.timeout(1000)}).catch(()=>null)
    if (health?.ok) { await health.arrayBuffer(); break }
    await sleep(75)
  }
  async function api(path,body) {
    const response = await fetch(admin+'/admin/v1/'+path,{
      method:body?'POST':'GET',redirect:'error',...deadline(),
      headers:{'Content-Type':'application/json',...(token && {Authorization:'Bearer '+token})},
      body:body && JSON.stringify(body),
    })
    assert.equal(response.status,200,path+' returned '+response.status)
    return response.json()
  }
  token = (await api('bootstrap',owner)).token
  const cert = await api('certificates/import',pem)
  const config = {
    listeners:[{id:'web',bind:host,port,protocol:'https',certificateIds:[cert.id]}],
    certificates:[cert],
  }
  await close(site)
  await api('publish',{baseRevision:0,config,reason:'续期演练入口'})

  browser = await chromium.launch({executablePath:process.env.CHROMIUM_PATH || undefined})
  const page = await browser.newPage({viewport:desktop,locale:'zh-CN'})
  page.setDefaultTimeout(12000)
  page.on('pageerror',e=>errors.push(e.name))
  await page.route('**/*',route=>{
    if (new URL(route.request().url()).origin===admin) return route.continue()
    errors.push('unexpected external request')
    return route.abort()
  })
  await page.goto(admin)
  await page.locator('input[name=username]').fill(owner.username)
  await page.locator('input[name=password]').fill(owner.password).catch(()=>{ throw Error('password field unavailable') })
  await page.locator('form button[type=submit]').click()
  await page.locator('nav a[href="#certificates"]').click()
  await page.getByRole('button',{name:'自动续期',exact:true}).click()
  const dialog = page.getByRole('dialog',{name:'证书自动续期'})
  const button = name => dialog.getByRole('button',{name,exact:true})
  const field = name => dialog.getByLabel(name,{exact:true})
  const advanced = dialog.locator('details').filter({hasText:'自定义 ACME 服务'})
  const summary = advanced.locator('summary')
  const directory = field('ACME 目录 URL'), ca = field('ACME CA 文件路径')
  const configDir = field('Certbot 配置目录'), isolated = '/var/lib/renew-test/internal/config'
  const agreement = dialog.getByRole('checkbox',{name:/我有权/})
  const url = 'https://ca.example.test:8443/acme/internal/directory'
  const issuer = '/run/renew test/issuer.pem', ingress = '/run/renew test/ingress.pem'
  async function expand() {
    await summary.waitFor()
    if (!await advanced.evaluate(el=>el.open)) await summary.click()
  }
  async function layout(target,name) {
    for (const viewport of [{width:320,height:800},{width:375,height:812},desktop]) {
      await page.setViewportSize(viewport)
      await target.evaluate(el=>el.scrollIntoView({block:'center'}))
      assert.ok(await target.evaluate(el=>[document.documentElement,el.closest('dialog'),el].every(item=>
        item && item.clientWidth<=innerWidth && item.scrollWidth<=item.clientWidth+1)),
        name+' overflows at '+viewport.width)
      if (shots) await page.screenshot({path:join(shots,'renewal-'+name+'-'+viewport.width+'.png'),animations:'disabled'})
    }
  }
  async function generate(source,server=null,trust=null) {
    await button('生成命令').click()
    const text = field('续期命令')
    const args = python(parseCommand,await text.inputValue())
    assert.equal(args.source,source)
    assert.equal(args.id,cert.id)
    assert.equal(args.listener,'web')
    assert.equal(args.port,port)
    assert.equal(args.sni,'portal.example.test')
    assert.equal(args.ca_file,ingress)
    assert.equal(args.acme_directory,server)
    assert.equal(args.acme_ca_file,trust)
    assert.equal(args.argv.includes('--server'),!!server)
    if (server) {
      assert.equal(args.argv[args.argv.indexOf('--server')+1],server)
      assert.equal(args.config_dir,isolated)
      assert.equal(args.argv[args.argv.indexOf('--config-dir')+1],isolated)
    } else assert.equal(args.config_dir,'/etc/letsencrypt')
    assert.ok(!args.argv.includes(issuer) && !args.argv.includes(ingress))
    if (source==='dns') await layout(text,'command')
    if (source==='pem') assert.deepEqual(args.argv,[])
    await button('返回修改').click()
    await button('生成命令').waitFor()
  }

  assert.equal(await field('续期证书').inputValue(),cert.id)
  assert.equal(await advanced.count(),0)
  await dialog.locator('summary').filter({hasText:'本机管理端口'}).click()
  await field('入口 CA 文件路径').fill(ingress)
  await button('HTTP 验证').click()
  assert.ok(!await advanced.evaluate(el=>el.open))
  await field('Certbot 通知邮箱').fill('ops@example.test')
  await agreement.check()
  await generate('webroot')
  await expand()
  await directory.fill('http://ca.example.test/dir')
  assert.ok(!await agreement.isChecked())
  await agreement.check()
  await summary.click()
  await button('生成命令').click()
  await dialog.getByRole('alert').filter({hasText:'ACME 目录'}).waitFor()
  assert.ok(await directory.isVisible())
  await directory.fill(url)
  assert.ok(!await agreement.isChecked())
  await configDir.fill('/etc/letsencrypt')
  await agreement.check()
  await button('生成命令').click()
  await dialog.getByRole('alert').filter({hasText:'Certbot 配置目录'}).waitFor()
  await configDir.fill(isolated)
  await ca.fill('/run/../issuer.pem')
  await agreement.check()
  await button('生成命令').click()
  await dialog.getByRole('alert').filter({hasText:'ACME CA'}).waitFor()
  await ca.fill(issuer)
  await agreement.check()
  await layout(advanced,'directory')
  await generate('webroot',url,issuer)

  await button('DNS 验证').click()
  assert.ok(!await agreement.isChecked())
  await expand()
  assert.equal(await directory.inputValue(),url)
  assert.equal(await ca.inputValue(),issuer)
  assert.equal(await configDir.inputValue(),isolated)
  await agreement.check()
  await generate('dns',url,issuer)
  await button('PEM 同步').click()
  assert.equal(await advanced.count(),0)
  assert.equal(await agreement.count(),0)
  await generate('pem')
  await button('HTTP 验证').click()
  await expand()
  assert.equal(await directory.inputValue(),url)
  assert.equal(await ca.inputValue(),issuer)
  assert.equal(await configDir.inputValue(),isolated)
  await ca.fill('')
  await agreement.check()
  await generate('webroot',url)
  assert.equal((await api('config')).revision,1)
  assert.deepEqual(errors,[])
  console.log('PASS  renewal editor, HTTP and DNS, PEM isolation, CA boundaries, offline CLI parser and mobile')
} finally {
  await browser?.close()
  if (gateway?.pid && gateway.exitCode===null && !gateway.signalCode) {
    const stopped = once(gateway,'exit')
    gateway.kill('SIGINT')
    const timer = setTimeout(()=>gateway.kill('SIGKILL'),5000)
    await stopped
    clearTimeout(timer)
  }
  for (const server of servers) if (server.listening) await close(server)
  await rm(base,{recursive:true,force:true})
}
