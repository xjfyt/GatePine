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
