import type { Aggregate, AggregateSource, Listener, Route, Service } from '../../types'

export function blankSource(): AggregateSource {
  return { name:'', serviceId:'', path:'', required:true }
}

export function blankAggregate(): Aggregate {
  return { timeoutMs:1000, sources:[blankSource(), blankSource()] }
}

export function aggregateHostIssue(host: string, validSite: (host: string) => boolean) {
  return !validSite(host) || host.includes('*') || /[^!-~]/.test(host)
    ? '聚合入口只接受精确域名或 IP，不含端口、尾点或通配符。' : ''
}

export function aggregatePathIssue(path: string) {
  if (path.length > 256) return '聚合路径最多 256 字节。'
  if (path === '/') return ''
  if (!path.startsWith('/') || path.slice(1).split('/').some(part =>
    !/^[a-zA-Z0-9._~-]+$/.test(part) || part === '.' || part === '..'))
    return '请填写精确路径，例如 /v1/items。每段只用英文字母、数字和 -._~，不能有空段、点段、查询串或编码。'
  return ''
}

export function withAggregatePaths(service: Service, input: string): Service {
  if (!input && !service.aggregatePaths) return service
  const paths = input.split(/\r?\n/).map(line => line.trim()).filter(Boolean)
  const draft = { ...service }
  if (paths.length) draft.aggregatePaths = paths
  else delete draft.aggregatePaths
  return draft
}

// Called only for syntactically valid IPs. URL canonicalizes IPv4-mapped IPv6.
function unicast(host: string) {
  const allowed = (octet: number) => octet > 0 && octet < 224
  if (!host.includes(':')) return allowed(Number(host.split('.')[0]))
  const ip = new URL('http://[' + host + ']').hostname.slice(1,-1)
  const mapped = /^::ffff:([a-f\d]+):[a-f\d]+$/.exec(ip)
  if (mapped) return allowed(Number.parseInt(mapped[1],16) >> 8)
  return ip !== '::' && !/^ff[a-f\d]{2}:/.test(ip)
}

export function aggregateServiceIssue(
  service: Service, listeners: Listener[], linked: Route[], validAddress: (host: string) => boolean,
) {
  const paths = service.aggregatePaths ?? []
  if (paths.length > 16) return '每个服务最多允许聚合读取 16 条路径。'
  for (const route of linked) {
    const lost = route.aggregate?.sources.find(s => s.serviceId === service.id && !paths.includes(s.path))
    if (lost) return '路由 ' + route.id + ' 仍在读取 ' + lost.path + '，请先修改该路由再撤销许可。'
  }
  if (!paths.length) return ''
  if (new Set(paths).size !== paths.length) return '聚合读取路径不能重复。'
  for (const [i,path] of paths.entries()) {
    const issue = aggregatePathIssue(path)
    if (issue) return '第 ' + (i+1) + ' 项 · ' + issue
  }
  if (!['http','https'].includes(service.protocol)) return '聚合读取仅支持 HTTP 或 HTTPS，请切回原协议或清空路径。'
  if (service.preserveHost || service.hostHeader !== undefined)
    return '允许聚合读取时，请将回源 Host 切换为目标节点。'
  if (service.llm || service.retries)
    return '允许聚合读取时，请关闭推理服务标记并将重试次数设为 0。'
  if (service.protocol === 'https' && !service.serverName) return '允许聚合读取的 HTTPS 服务必须填写回源 TLS 校验名。'
  const ports = new Map(listeners.filter(l => l.protocol !== 'udp').map(l => [l.port,l.id]))
  for (const [i,node] of service.endpoints.entries()) {
    const label = '聚合源节点 ' + (i+1)
    if (!validAddress(node.host) || !unicast(node.host)) return label + ' 需要固定的单播 IP。'
    const listener = ports.get(node.port)
    if (listener) return label + ' 的端口与监听器 ' + listener + ' 相同，请更换端口。'
  }
  return ''
}

export function aggregateOptions(value: Aggregate | undefined, services: Service[]) {
  const timeout = value?.timeoutMs === undefined ? 1000 : value.timeoutMs
  if (!Number.isInteger(timeout) || timeout < 50 || timeout > 5000)
    throw Error('聚合总超时须为 50 至 5000 毫秒的整数。')
  if (!value || value.sources.length < 2 || value.sources.length > 4)
    throw Error('请配置 2 至 4 个聚合源。')
  const names = new Set<string>()
  const targets = new Set<string>()
  for (const [i,source] of value.sources.entries()) {
    const label = '源 ' + (i+1)
    if (source.required !== undefined && typeof source.required !== 'boolean')
      throw Error(label + ' 的必需设置无效，请重新勾选。')
    if (!/^[a-z][a-z0-9_]{0,31}$/.test(source.name))
      throw Error(label + ' 的名称须以小写字母开头，只用小写字母、数字和下划线，最多 32 位。')
    if (names.has(source.name)) throw Error(label + ' 的名称与前面的源重复。')
    names.add(source.name)
    const service = services.find(s => s.id === source.serviceId)
    if (!service || !['http','https'].includes(service.protocol)) throw Error(label + ' 请选择 HTTP 或 HTTPS 服务。')
    if (service.preserveHost || service.hostHeader !== undefined)
      throw Error(label + ' 的回源 Host 必须使用目标节点。')
    if (aggregatePathIssue(source.path) || !service.aggregatePaths?.includes(source.path))
      throw Error(label + ' 的路径未获服务许可，请重新选择。')
    const target = service.id + source.path
    if (targets.has(target)) throw Error(label + ' 的服务和路径与前面的源重复。')
    targets.add(target)
  }
  if (!value.sources.some(s => s.required !== false)) throw Error('请至少将一个源设为必需。')
  return {
    exactPath:true, methods:['GET'],
    aggregate:{ ...value, sources:value.sources.map(s => ({ ...s })) },
  }
}
