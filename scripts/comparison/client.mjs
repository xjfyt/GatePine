import http from 'node:http'
import { setTimeout as sleep } from 'node:timers/promises'
import { randomBytes } from 'node:crypto'
import assert from 'node:assert/strict'
import { stdin } from 'node:process'

const { origin, gatepine, nginx, setup, rounds, windowMs, concurrency, rate } =
  JSON.parse(await new Response(stdin).text())
const url = 'http://' + gatepine + ':9080/admin/v1/'
let token
async function api(path, body) {
  const res = await fetch(url + path, {
    method: body ? 'POST' : 'GET', signal: AbortSignal.timeout(5000),
    headers: { 'content-type': 'application/json', ...(token ? { authorization:'Bearer ' + token } : {}) },
    body: body ? JSON.stringify(body) : undefined
  })
  if (!res.ok) throw Error(path + ' HTTP ' + res.status)
  return res.json()
}
async function configure() {
  let status
  for (let a=0; a<30; a++) {
    try { status = await api('status'); break }
    catch { await sleep(100) }
  }
  assert.equal(status?.initialized, false, 'expected a fresh GatePine instance')
  token = (await api('bootstrap', {
    username:'bench', password: randomBytes(24).toString('hex'), bootstrapToken:setup
  })).token
  const config = {
    listeners: [{ id:'web', protocol:'http', bind:'0.0.0.0', port:8080 }],
    services: [{ id:'synthetic', protocol:'http', endpoints:[{host:origin,port:9000,weight:1}], preserveHost:true }],
    routes: [{id:'main', listenerId:'web', host:'bench.test', pathPrefix:'/', action:'proxy', serviceId:'synthetic'}],
    policies: [], certificates: []
  }
  const write = await api('publish', {config, baseRevision:0, reason:'Isolated comparison'})
  assert.equal(write.revision, 1)
  return status.version
}
const version = await configure()
const hosts = {origin, nginx, gatepine}
const agents = Object.fromEntries(Object.keys(hosts).map(k =>
  [k,new http.Agent({keepAlive:true, maxSockets:concurrency, maxFreeSockets:concurrency})]))
const goodBody = Buffer.from('pong')

async function sockets(){return Number(await (await fetch('http://'+origin+':9000/connections')).text())}

function get(host, timing) {
  return new Promise((resolve, reject) => {
    const start = performance.now()
    const req = http.get({
      hostname: hosts[host], port:host === 'origin' ? 9000 : 8080, path:'/echo?probe=1',
      agent:agents[host], timeout:5000, headers:{host:'bench.test'}
    }, res => {
      let chunk
      res.on('data', data => {chunk = chunk ? Buffer.concat([chunk,data]) : data})
      res.once('error', reject)
      res.once('end', () => {
        const finish = performance.now()
        if (!chunk?.equals(goodBody) || res.statusCode !== 200 || res.httpVersion !== '1.1') {
          return reject(Error(host + ' incorrect reply, HTTP ' + res.statusCode))
        }
        timing?.(start, finish, req.reusedSocket)
        resolve()
      })
    })
    req.once('timeout', () => req.destroy(Error('timeout')))
    req.once('error', reject)
  })
}
function stats(values) {
  values.sort((a,b)=>a-b)
  const at = p => +values[Math.ceil(p*values.length)-1].toFixed(4)
  return { p50:at(.50), p95:at(.95), p99:at(.99), max:at(1) }
}
async function closed(host, ms) {
  const totalSockets=await sockets()
  const delays = []
  let freshSockets = 0
  const done = (s,e,reused) => { delays.push(e-s); if (!reused) freshSockets++ }
  const start = performance.now()
  async function worker() {
    do { await get(host, done) } while(performance.now()-start < ms)
  }
  await Promise.all(Array.from({length:concurrency}, worker))
  const elapsed = performance.now() - start
  return {host, requests:delays.length, errors:0, upstreamSockets:(await sockets())-totalSockets, freshSockets, ms:+elapsed.toFixed(2),
    rps:Math.round(delays.length*1000/elapsed), latencyMs:stats(delays)}
}
// Fixed offered load. Do not wait for completions before issuing the next request.
// Report both send-to-finish and deadline-to-finish to expose client scheduling noise.
async function open(host) {
  const totalSockets=await sockets()
  const n = Math.round(rate * windowMs / 1000)
  const waits = [], delays = [], corrected = []
  let launched = 0, freshSockets = 0, highWater = 0
  const start = performance.now()
  await new Promise((resolve,reject) => {
    function dispatch() {
      const elapsed = performance.now()-start
      while (launched < n && launched*1000/rate <= elapsed) {
        if (launched - delays.length >= concurrency*16) {
          if (elapsed > windowMs + 5000) return reject(Error(host + ' fixed-rate test stalled'))
          break
        }
        const deadline = start + launched++ * 1000/rate
        highWater = Math.max(highWater,launched-delays.length)
        get(host,(s,e,reused) => {
          if (!reused) freshSockets++
          waits.push(s-deadline)
          delays.push(e-s)
          corrected.push(e-deadline)
          if (delays.length === n) resolve()
        }).catch(reject)
      }
      if (launched < n) setImmediate(dispatch)
    }
    dispatch()
  })
  const elapsed = performance.now() - start
  return {host, requests:delays.length, errors:0, upstreamSockets:(await sockets())-totalSockets, freshSockets, highWater, ms:+elapsed.toFixed(2),
    rps:Math.round(delays.length*1000/elapsed), latencyMs:stats(delays),
    dispatchLagMs:stats(waits), scheduledLatencyMs:stats(corrected)}
}

for (const host of Object.keys(hosts)) {
  await get(host)
  await closed(host,500)
}
const direct = await closed('origin',windowMs)
const throughput = [], fixed = []
for (let round=0;round<rounds;round++) {
  const pair = round%2 ? ['gatepine','nginx'] : ['nginx','gatepine']
  for (const host of pair) {
    throughput.push({round:round+1,...await closed(host,windowMs)})
    console.error(JSON.stringify(throughput.at(-1)))
  }
  for (const host of pair.reverse()) {
    fixed.push({round:round+1,...await open(host)})
    console.error(JSON.stringify(fixed.at(-1)))
  }
  console.error('completed round '+(round+1))
}
const metrics = await api('metrics')
assert.equal(metrics.errors,0)
for(const a of Object.values(agents)) a.destroy()
console.log(JSON.stringify({version,node:process.version, direct,throughput,fixed,
  gatepineMetrics:{requests:metrics.requests,errors:metrics.errors,rssBytes:metrics.rssBytes}}))
