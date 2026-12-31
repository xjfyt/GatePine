type PairKind = 'header' | 'query'

// Split once so that the value may contain another colon or equals sign.
export function readPairs(text: string, kind: PairKind) {
  const header = kind === 'header'
  const separator = header ? ':' : '='
  const pairs = new Map<string, string>()
  for (const [i, raw] of text.split(/\r?\n/).entries()) {
    const line = raw.trim()
    if (!line) continue
    const index = line.indexOf(separator)
    const name = line.slice(0, index).trim()
    const label = (header ? '请求头' : '查询条件') + '第 ' + (i + 1) + ' 行'
    if (index <= 0 || !name) throw new Error(label + '需要名称和分隔符 ' + separator)
    if (header && !/^[!#$%&'*+.^_|`~\w-]+$/.test(name)) throw new Error(label + '的字段名无效')
    const key = header ? name.toLowerCase() : name
    if (pairs.has(key)) throw new Error(label + '存在重复字段 ' + key)
    pairs.set(key, line.slice(index + 1).trim())
  }
  return Object.fromEntries(pairs)
}

export function writePairs(value: Record<string, string>) {
  return Object.entries(value).map(([key, val]) => key + ': ' + val).join('\n')
}

export type PrefixMode = 'keep' | 'strip' | 'replace'

// Require canonical UTF-8 percent escapes for route prefixes, as on the data plane.
function pathIssue(value: string, prefix: boolean): string {
  if (!value.startsWith('/') || /[^!-~]|[?#\\]|\/\//.test(value))
    return '请使用以 / 开头的路径，去除查询串、空格和连续斜杠，中文请先进行 URL 编码。'
  if (prefix && value !== '/' && value.endsWith('/'))
    return '除根路径外，匹配和改写路径不能以 / 结尾。'
  if (value.length > 16384) return '路径长度不能超过 16384 字节。'
  let decoded: string
  try {
    decoded = decodeURIComponent(value)
  } catch {
    return '百分号编码无效，请使用 UTF-8 编码。'
  }
  if (/%(?:2f|5c|25)/i.test(value) || /[\x00-\x1f\x7f]/.test(decoded))
    return '路径不能含编码的分隔符、控制字符或重复编码。'
  if (decoded.split('/').some(item => item === '.' || item === '..'))
    return '路径不能包含 . 或 .. 段。'
  if (prefix && value.match(/%../g)?.some(item =>
    item !== item.toUpperCase() || /[a-z0-9._~-]/i.test(decodeOctet(item))
  )) return '请使用大写百分号编码，字母、数字和 . _ ~ - 应直接填写。'
  return ''
}

function decodeOctet(escape: string) {
  return String.fromCharCode(Number.parseInt(escape.slice(1), 16))
}

export function checkPrefix(value: string) {
  return pathIssue(value, true)
}

export function exampleRewrite(prefix: string, mode: PrefixMode, replacement: string, exact = false) {
  const output = mode === 'strip' ? '/' : mode === 'replace' ? replacement : prefix
  if (exact) return prefix + '?page=2 → ' + output + '?page=2'
  const sample = (base: string) => (base === '/' ? '' : base) + '/orders?page=2'
  return sample(prefix) + ' → ' + sample(output)
}

export const redirectOptions = new Map([
  [0, '默认 · 307'],
  [301, '301 · 永久移动'],
  [302, '302 · 临时移动'],
  [303, '303 · 查看其他地址'],
  [307, '307 · 临时，保留请求方法'],
  [308, '308 · 永久，保留请求方法'],
])

export function redirectIssue(value: string, code: number, keepQuery = false) {
  if (!redirectOptions.has(code)) return '请选择有效的重定向状态码。'
  if (keepQuery && (!value.startsWith('/') || value.startsWith('//') || /[?#]/.test(value)))
    return '请改用不含 ? 或 # 的站内路径，或取消勾选“保留原查询参数”。'
  if (value.length > 8192 || /[^!-~]|\\/.test(value))
    return '重定向地址限 8192 字节，不能有空格或反斜杠，中文请先进行 URL 编码。'
  if (value.startsWith('/')) return pathIssue(value.split(/[?#]/, 1)[0] ?? '', false)
  const hint = '请填写 HTTP、HTTPS 地址或以 / 开头的站内路径。'
  if (!/^https?:\/\/[^/]/.test(value)) return hint
  try {
    const url = new URL(value)
    if (url.username || url.password) return '重定向地址不得携带账号信息。'
  } catch { return hint }
  return ''
}
