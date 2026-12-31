const http = require('node:http')
let opened = 0
const server = http.createServer((req, res) => {
  if (req.url === '/connections') return res.end(String(opened))
  if (req.method !== 'GET' || req.url !== '/echo?probe=1' ||
      req.httpVersion !== '1.1' || req.headers.host !== 'bench.test') {
    res.writeHead(400)
    res.end('incorrect request')
    return
  }
  res.writeHead(200, { 'content-type': 'text/plain', 'content-length': '4' })
  res.end('pong')
})
server.on('connection', () => {opened++})
server.keepAliveTimeout = 60000
server.listen(9000, '0.0.0.0')
