export interface RenewalPlan {
  id:string; listener:string; names:string[]; sni:string; port:number; connect:string
  source:'pem'|'dns'|'webroot'; directory:string; email:string; agree:boolean
  dnsPlugin:string; dnsFile:string; tokenFile:string; adminPort:number; caFile:string
  days:number; hours:number; statusDir?:string
  acmeDirectory?:string; acmeCaFile?:string; acmeConfigDir?:string
}

function ip(host:string) {
  if (host.includes(':')) {
    if (!/^[0-9a-f:.]+$/i.test(host)) return false
    try { return new URL('http://['+host+']').hostname.startsWith('[') }
    catch { return false }
  }
  const parts=host.split('.')
  return parts.length===4 && parts.every(p=>/^(0|[1-9][0-9]{0,2})$/.test(p) && Number(p)<=255)
}

function dns(name:string) {
  return name.length<=253 && !/^[.0-9]+$/.test(name) && name.split('.').every(
    p=>/^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$/i.test(p))
}

export function covers(names:string[], host:string) {
  if (!dns(host) && !ip(host)) return false
  const dot=host.indexOf('.')
  return names.some(n=>n.toLowerCase()===host.toLowerCase() ||
    (dot>0 && !ip(host) && n.toLowerCase()==='*'+host.slice(dot).toLowerCase()))
}

function path(value:string) {
  return value.length<=512 && /^\/[a-zA-Z0-9_.\-/ ]+$/.test(value) &&
    !value.split('/').some(p=>p==='..'||p==='.') && value.trim()===value
}
const range=(n:number,max:number)=>Number.isInteger(n) && n>=1 && n<=max

// Validate the original spelling. A browser URL parser normalizes dot
// segments, numeric hosts and whitespace before callers can reject them.
function validDirectory(value:string) {
  if (value.length>1024) return false
  const match=/^https:\/\/(\[[A-Fa-f0-9:.]+\]|[a-zA-Z0-9.-]+)(?::([0-9]{1,5}))?(\/[a-zA-Z0-9._~/-]+)$/.exec(value)
  if (!match) return false
  const [,host,port,pathname]=match
  if (port && !range(Number(port),65535)) return false
  if (pathname.includes('//') || pathname.split('/').some(p=>p==='.' || p==='..')) return false
  return host.startsWith('[') ? host.includes(':') && ip(host.slice(1,-1)) : dns(host) || ip(host)
}

function acmePath(value:string) {
  return path(value) && value.slice(1).split('/').every(part=>part.trim().length>0)
}

type AcmeField='acmeDirectory'|'acmeCaFile'|'acmeConfigDir'
function acmeIssue(p:RenewalPlan):{field:AcmeField;error:string}|undefined {
  if (p.acmeDirectory && !validDirectory(p.acmeDirectory))
    return {field:'acmeDirectory',error:'ACME 目录须为完整 HTTPS 地址，含非根路径，不含凭据、查询或片段。'}
  if (p.acmeCaFile && !p.acmeDirectory)
    return {field:'acmeDirectory',error:'指定 ACME CA 文件时，请同时填写 ACME 目录 URL。'}
  if (p.acmeConfigDir && !p.acmeDirectory)
    return {field:'acmeDirectory',error:'指定独立 Certbot 配置目录时，请同时填写 ACME 目录 URL。'}
  if (p.acmeDirectory && (!p.acmeConfigDir || !acmePath(p.acmeConfigDir) || p.acmeConfigDir==='/etc/letsencrypt'))
    return {field:'acmeConfigDir',error:'请填写独立的 Certbot 配置目录，须为非默认目录的绝对路径。'}
  if (p.acmeCaFile && !acmePath(p.acmeCaFile))
    return {field:'acmeCaFile',error:'ACME CA 文件须为本机 PEM 文件的绝对路径，不含空段或相对路径段。'}
}

// Reject malformed fields before interpolation. Only fixed option names can
// become switches. POSIX single quotes preserve spaces and literal wildcards.
export function renewalCommand(p:RenewalPlan):{error:string; command:string; field?:AcmeField} {
  const fail=(error:string)=>({error,command:''})
  if(!/^[a-z0-9][a-z0-9_.-]{0,63}$/i.test(p.id) || !/^[a-z0-9_.-]{1,64}$/i.test(p.listener))
    return fail('所选标识不符合续期工具的命名要求。')
  if (!p.names.length || !covers(p.names,p.sni)) return fail('请填写证书覆盖的具体域名或 IP，不可使用通配符。')
  if (!ip(p.connect)) return fail('请填写实例的直连 IP 地址。')
  if (!range(p.port,65535) || !range(p.adminPort,65535)) return fail('端口必须是 1 到 65535 的整数。')
  if (!range(p.days,90) || !range(p.hours,24)) return fail('提前天数为 1 至 90，检查间隔为 1 至 24 小时，均为整数。')
  if (!path(p.tokenFile) || (p.caFile && !path(p.caFile))) return fail('密钥与 CA 文件请使用绝对路径，仅支持英文、数字、空格、点、横线和下划线。')
  const lines=['python3 scripts/renew.py']
  function add(option:string,value:string|number) {
    lines.push('--'+option+"='"+String(value).replaceAll("'", "'\\''")+"'")
  }
  add('id',p.id)
  add('listener',p.listener)
  add('sni',p.sni)
  add('source',p.source)
  if (p.source==='pem') {
    if(!path(p.directory)) return fail('请填写 PEM 证书目录的绝对路径。')
    add('pem-dir',p.directory)
  } else if (p.source==='webroot'||p.source==='dns') {
    if(!p.names.every(n=>dns(n.replace(/^\*\./,'')))) return fail('证书包含非 DNS 名称，请使用 PEM 同步。')
    if(p.source==='webroot') {
      if(p.names.some(n=>n.startsWith('*.'))) return fail('通配符证书请选择 DNS 验证或 PEM 同步。')
      if(!path(p.directory)) return fail('请填写 HTTP 验证根目录的绝对路径。')
      add('webroot',p.directory)
    } else {
      if(!/^dns-[a-z][a-z0-9-]{0,62}$/.test(p.dnsPlugin) || !path(p.dnsFile)) return fail('请核对 DNS 插件名和 DNS 凭据文件路径。')
      add('dns-plugin',p.dnsPlugin)
      add('dns-credentials',p.dnsFile)
    }
    if(!/^[a-zA-Z0-9_+.-]{1,64}@[^@]+$/.test(p.email) || !dns(p.email.split('@')[1])) return fail('请填写 Certbot 通知邮箱。')
    const issue=acmeIssue(p)
    if (issue) return {...issue,command:''}
    if (p.acmeDirectory && p.acmeConfigDir) {
      add('acme-directory',p.acmeDirectory)
      if (p.acmeCaFile) add('acme-ca-file',p.acmeCaFile)
      add('config-dir',p.acmeConfigDir)
    }
    if(!p.agree) return fail('请确认已获授权并接受 CA 服务条款。')
    for(const name of p.names) add('domain',name)
    add('email',p.email)
    lines.push('--agree-tos')
  } else return fail('请选择续期方式。')
  add('connect',p.connect)
  add('port',p.port)
  if (p.caFile) add('ca-file',p.caFile)
  add('admin','http://127.0.0.1:'+p.adminPort)
  add('token-file',p.tokenFile)
  if (p.statusDir) {
    if (!path(p.statusDir) || !p.statusDir.replaceAll('/','').trim())
      return fail('续期状态目录须为专用的绝对路径。')
    add('status-dir',p.statusDir)
  }
  add('renew-before-days',p.days)
  add('interval-hours',p.hours)
  lines.push('--watch --apply')
  return {command:lines.join(' \\\n  '),error:''}
}
