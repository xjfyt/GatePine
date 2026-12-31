// Browser interoperability check against an ephemeral in-process OpenID Provider.
// Only loopback origins and synthetic accounts are used. No credentials are logged.
import { chromium } from 'playwright-core'
import { strict as assert } from 'node:assert'
import { createHash, generateKeyPairSync, randomBytes, sign } from 'node:crypto'
import { createServer } from 'node:http'
import { once } from 'node:events'
import { spawn } from 'node:child_process'
import { mkdtemp, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { setTimeout as sleep } from 'node:timers/promises'

const root=await mkdtemp(join(tmpdir(),'gatepine-oidc-test-'))
const random=()=>randomBytes(25).toString('base64url')
const {publicKey,privateKey}=generateKeyPairSync('rsa',{modulusLength:2048})
const clientId='browser-test'
const clientSecret=random()
const codes=new Map()
const key={...publicKey.export({format:'jwk'}),kid:'fixture',use:'sig',alg:'RS256'}
const listen=async s=>{
  s.listen(0,'127.0.0.1')
  await once(s,'listening')
  return 'http://127.0.0.1:'+s.address().port
}
const temp=createServer()
const origin=await listen(temp)
await new Promise(resolve=>temp.close(resolve))
const callback=origin+'/admin/v1/oidc/callback'
const encoded=value=>Buffer.from(JSON.stringify(value)).toString('base64url')
function idToken(iss,nonce,sub){
 const iat=Math.floor(Date.now()/1000)
 const payload=encoded({iss,sub,aud:clientId,nonce,iat,exp:iat+180})
 const signed=encoded({alg:'RS256',typ:'JWT',kid:key.kid})+'.'+payload
 return signed+'.'+sign('RSA-SHA256',Buffer.from(signed),privateKey).toString('base64url')
}
let subject='local-oidc-01'
let active, browser
const errors=[]
const provider=createServer(async(req,res)=>{
  try{
    const url=new URL(req.url,issuer)
    const reply=data=>{res.writeHead(200,{'content-type':'application/json'});res.end(JSON.stringify(data))}
    switch(url.pathname){
     case '/.well-known/openid-configuration':
      return reply({issuer,authorization_endpoint:issuer+'/authorize',token_endpoint:issuer+'/token',
        jwks_uri:issuer+'/keys',response_types_supported:['code'],subject_types_supported:['public'],
        scopes_supported:['openid'],token_endpoint_auth_methods_supported:['client_secret_basic','client_secret_post'],
        id_token_signing_alg_values_supported:['RS256'],code_challenge_methods_supported:['S256']})
     case '/keys':return reply({keys:[key]})
     case '/authorize':{
      const params=url.searchParams
      assert.equal(params.get('response_type'),'code')
      assert.equal(params.get('client_id'),clientId)
      assert.equal(params.get('redirect_uri'),callback)
      assert.equal(params.get('code_challenge_method'),'S256')
      assert.ok(params.get('nonce') && params.get('state'))
      const code=random()
      codes.set(code,{params,subject})
      const next=new URL(callback)
      next.searchParams.set('state',params.get('state'))
      next.searchParams.set('code',code)
      res.writeHead(302,{Location:next.href});return res.end()
     }
     case '/token':{
      let body=''
      for await(const part of req)body+=part
      const form=new URLSearchParams(body),code=form.get('code')
      const entry=codes.get(code)
      codes.delete(code)
      assert.ok(entry && form.get('grant_type')==='authorization_code')
      assert.ok(form.get('client_secret')===clientSecret ||
        req.headers.authorization==='Basic '+Buffer.from(clientId+':'+clientSecret).toString('base64'))
      const challenge=createHash('sha256').update(form.get('code_verifier')).digest('base64url')
      assert.ok(challenge===entry.params.get('code_challenge'))
      return reply({access_token:random(),token_type:'Bearer',expires_in:180,
        id_token:idToken(issuer,entry.params.get('nonce'),entry.subject)})
     }
     default:res.writeHead(404);res.end()
    }
  } catch(e){errors.push(e.name);res.writeHead(400);res.end()}
})
const issuer=await listen(provider)
const account={username:'localowner',password:random()}
let bearer
async function api(path,body,method=body?'POST':'GET'){
 const headers={'content-type':'application/json'}
 if(bearer)headers.Authorization='Bearer '+bearer
 const res=await fetch(origin+'/admin/v1/'+path,{method,headers,body:body?JSON.stringify(body):undefined})
 assert.ok(res.ok,path+' HTTP '+res.status)
 return res.status===204?null:res.json()
}
async function start(auto){
 const env={...process.env,GATEPINE_BOOTSTRAP_TOKEN:'',GATEPINE_OIDC_ISSUER:issuer,
  GATEPINE_OIDC_CLIENT_ID:clientId,GATEPINE_OIDC_CLIENT_SECRET:clientSecret,
  GATEPINE_OIDC_REDIRECT_URI:callback,GATEPINE_OIDC_LABEL:'Lab SSO',GATEPINE_OIDC_AUTO_PROVISION:String(auto)}
 active=spawn(resolve(process.argv[2]||'target/debug/gatepine'),['--admin',new URL(origin).host,'--data-dir',root],{env,stdio:'inherit'})
 for(let i=0;i<140;i++){
   if(active.exitCode!==null)throw Error('test gateway did not start')
   const status=await api('status').catch(()=>null)
   if(status){if(status.initialized)assert.ok(status.oidc);return status}
   await sleep(65)
 }
 throw Error('gateway startup timeout')
}
async function stop(){
 if(active?.pid && active.exitCode===null){
  const end=once(active,'exit')
  active.kill('SIGINT')
  await end
 }
}
async function login(expected){
 const context=await browser.newContext()
 try{
  const page=await context.newPage()
  page.setDefaultTimeout(7500)
  page.on('pageerror',e=>errors.push(e.name))
  await page.goto(origin)
  await page.getByText('Lab SSO',{exact:false}).first().click()
  if(!expected){
    await page.waitForSelector('[role=alert]')
    assert.equal(await page.locator('nav').count(),0)
  } else {
    await page.locator('nav').waitFor()
    const profile=await page.locator('.gp-profile').innerText()
    assert.ok(profile.includes(expected),'unexpected SSO role')
    assert.ok(!page.url().includes('?'))
  }
 }finally{await context.close()}
}
try{
 const status=await start(false)
 assert.equal(status.initialized,false)
 bearer=(await api('bootstrap',account)).token
 browser=await chromium.launch({executablePath:process.env.CHROMIUM_PATH || undefined})
 await login(null)
 await api('users/linked',{role:'operator',disabled:false,oidcSubject:subject,createOnly:true},'PUT')
 await login('运维人员')
 await api('users/linked',{role:'viewer',disabled:false},'PUT')
 await login('观察者')
 await api('users/linked',{role:'viewer',disabled:true},'PUT')
 await login(null)
 await stop()
 await start(true)
 subject='local-oidc-02'
 await login('观察者')
 assert.deepEqual(errors,[])
 assert.equal(codes.size,0)
 console.log('PASS  loopback OIDC, explicit binding, operator, role change, disable and auto-provisioned viewer')
}finally{
 await browser?.close()
 await stop()
 provider.close()
 await rm(root,{recursive:true,force:true})
}
