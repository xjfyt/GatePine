const http = require('node:http')
const size = Number(process.env.RESPONSE_BYTES || 4)
if (!Number.isInteger(size) || size < 1 || size > 1048576) throw Error('bad response size')
const payload = Buffer.alloc(size, 'pong')
let opened = 0
const server = http.createServer((req, res) => {
  if (req.url === '/connections') return res.end(String(opened))
  if (req.method !== 'GET' || req.url !== '/echo?probe=1' ||
      req.httpVersion !== '1.1' || req.headers.host !== 'bench.test') {
    res.writeHead(400)
    res.end('incorrect request')
    return
  }
  res.writeHead(200, { 'content-type': 'text/plain', 'content-length': String(size) })
  res.end(payload)
})
server.on('connection', () => {opened++})
server.keepAliveTimeout = 60000
const port = Number(process.env.ORIGIN_PORT || 9000)
server.listen(port, process.env.ORIGIN_BIND || '0.0.0.0', () => {
  if (port === 0) console.log(server.address().port)
})
