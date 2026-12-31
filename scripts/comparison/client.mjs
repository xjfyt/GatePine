import http from 'node:http'
import { setTimeout as sleep } from 'node:timers/promises'
import { randomBytes } from 'node:crypto'
import assert from 'node:assert/strict'
import { stdin } from 'node:process'

const { origin, gatepine, nginx, setup, rounds, windowMs, concurrency, rate,
  originPort=9000, gatewayPort=8080, adminPort=9080, responseBytes=4, warmupMs=500 } =
  JSON.parse(await new Response(stdin).text())
const url = 'http://' + gatepine + ':' + adminPort + '/admin/v1/'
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
    listeners: [{ id:'web', protocol:'http', bind:'0.0.0.0', port:gatewayPort }],
    services: [{ id:'synthetic', protocol:'http', endpoints:[{host:origin,port:originPort,weight:1}], preserveHost:true }],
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
const goodBody = Buffer.alloc(responseBytes, 'pong')

async function sockets(){return Number(await (await fetch('http://'+origin+':'+originPort+'/connections')).text())}

function get(host, timing) {
  return new Promise((resolve, reject) => {
    const start = performance.now()
    const req = http.get({
      hostname: hosts[host], port:host === 'origin' ? originPort : gatewayPort, path:'/echo?probe=1',
      agent:agents[host], timeout:5000, headers:{host:'bench.test'}
    }, res => {
      let received = 0, valid = true
      // Compare segments in place. Repeated Buffer.concat would measure the client's
      // copying costs and would penalize a proxy that splits a large response.
      res.on('data', data => {
        const end = received + data.length
        if (received === 0 && end === responseBytes) valid = data.equals(goodBody)
        else if (end > responseBytes || data.compare(goodBody,received,end) !== 0) valid = false
        received = end
      })
      res.once('error', reject)
      res.once('end', () => {
        const finish = performance.now()
        if (!valid || received !== responseBytes || res.statusCode !== 200 || res.httpVersion !== '1.1') {
          const kind = res.statusCode === 200 ? 'incorrectReply' : 'http' + res.statusCode
          return reject(Object.assign(Error(host + ' incorrect reply, HTTP ' + res.statusCode), {code:kind}))
        }
        timing?.(start, finish, req.reusedSocket)
        resolve()
      })
    })
    req.once('timeout', () => req.destroy(Object.assign(Error('timeout'), {code:'timeout'})))
    req.once('error', reject)
  })
}

// Bounded histograms keep memory independent of the number of requests. Return
// nearest-rank upper bounds at 100 ns to 10 ms, 10 us to 1 s, then 1 ms to 60 s.
function histogram() {
  const counts = new Uint32Array(258001)
  let n = 0, max = 0
  function add(ms) {
    const slot = ms <= 10 ? Math.ceil(ms*10000)
      : ms <= 1000 ? 99000 + Math.ceil(ms*100)
      : Math.min(258000,198000 + Math.ceil(ms))
    counts[Math.max(0, slot)]++
    n++
    max = Math.max(ms,max)
  }
  function at(p) {
    let rank = Math.ceil(p*n)
    for (let i=0; i<counts.length; i++) {
      rank -= counts[i]
      if (rank <= 0) {
        const bound = i <= 100000 ? i/10000 : i <= 199000 ? (i-99000)/100 : i-198000
        const upper = Math.ceil(max*10000)/10000
        return i === counts.length - 1 ? upper : Math.min(bound,upper)
      }
    }
    throw Error('empty latency histogram')
  }
  return {add, stats:() => n ? {p50:at(.50), p95:at(.95), p99:at(.99), max:Math.ceil(max*10000)/10000} : null}
}

function sample(host) {
  const delays = histogram()
  const errorsByType = Object.create(null)
  let success = 0, errors = 0, freshSockets = 0
  function done(s,e,reused) {
    delays.add(e-s)
    success++
    if (!reused) freshSockets++
  }
  function fail(error, count=1) {
    errors += count
    const key = error.code || 'transport'
    errorsByType[key] = (errorsByType[key] || 0) + count
  }
  async function report(elapsed, totalSockets) {
    const requests = success + errors
    const successfulRate = success * 1000 / elapsed
    return {host, requests, success, errors, errorRate:errors/requests, errorsByType,
      upstreamSockets:(await sockets())-totalSockets, freshSockets, ms:+elapsed.toFixed(2),
      rps:Math.round(successfulRate), bodyMiBps:+(successfulRate*responseBytes/1048576).toFixed(4),
      latencyMs:delays.stats()}
  }
  return {done, fail, report}
}
async function closed(host, ms) {
  const totalSockets=await sockets()
  const {done,fail,report} = sample(host)
  const start = performance.now()
  async function worker() {
    do {
      try { await get(host, done) }
      catch (error) { fail(error) }
    } while(performance.now()-start < ms)
  }
  await Promise.all(Array.from({length:concurrency}, worker))
  return report(performance.now()-start, totalSockets)
}
// Fixed offered load. Do not wait for completions before issuing the next request.
// Report both send-to-finish and deadline-to-finish to expose client scheduling noise.
async function open(host) {
  const totalSockets=await sockets()
  const n = Math.round(rate * windowMs / 1000)
  const waits = histogram(), corrected = histogram()
  const {done,fail,report} = sample(host)
  let launched = 0, finished = 0, highWater = 0
  const start = performance.now()
  await new Promise(resolve => {
    function complete() {
      if (++finished === n) resolve()
    }
    function dispatch() {
      const elapsed = performance.now()-start
      while (launched < n && launched*1000/rate <= elapsed) {
        if (launched - finished >= concurrency*16) {
          if (elapsed > windowMs + 5000) {
            // Preserve completed observations even when the client cannot keep up.
            fail({code:'notDispatched'}, n-launched)
            finished += n-launched
            launched = n
          }
          break
        }
        const deadline = start + launched++ * 1000/rate
        highWater = Math.max(highWater,launched-finished)
        get(host,(s,e,reused) => {
          done(s,e,reused)
          waits.add(s-deadline)
          corrected.add(e-deadline)
        }).then(complete, error => {fail(error); complete()})
      }
      if (launched < n) setImmediate(dispatch)
    }
    dispatch()
  })
  const result = await report(performance.now()-start, totalSockets)
  return {...result, highWater, dispatchLagMs:waits.stats(), scheduledLatencyMs:corrected.stats()}
}

for (const host of Object.keys(hosts)) {
  await get(host)
  if (warmupMs) assert.equal((await closed(host,warmupMs)).errors, 0, host + ' warmup errors')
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
for(const a of Object.values(agents)) a.destroy()
console.log(JSON.stringify({version,node:process.version, direct,throughput,fixed,
  gatepineMetrics:{requests:metrics.requests,errors:metrics.errors,rssBytes:metrics.rssBytes}}))
