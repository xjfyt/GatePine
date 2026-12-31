#!/usr/bin/env node
import { existsSync, readFileSync, readdirSync, realpathSync } from 'node:fs'
import { dirname, isAbsolute, relative, resolve, sep } from 'node:path'
import { fileURLToPath } from 'node:url'

const root = realpathSync(fileURLToPath(new URL('../', import.meta.url)))
const strict = process.argv.includes('--strict')
let checked = 0
let errors = 0
let warnings = 0
const numbered = /^\d{2}-[a-z0-9]+(?:-[a-z0-9]+)*$/
const docs = resolve(root, 'docs')
const exceptions = new Set(['docs/README.md', 'docs/00-doc-rules.md'])
const labels = ['零', '一', '二', '三', '四', '五', '六', '七', '八', '九']

function report(file, line, message, advisory = false) {
  const warn = advisory && !strict
  if (warn) warnings++
  else errors++
  console.error(`${warn ? '提示' : '错误'} ${file}:${line}  ${message}`)
}

function numeral(n) {
  if (n < 10) return labels[n]
  if (n > 99) return String(n)
  return (n >= 20 ? labels[Math.floor(n / 10)] : '') + '十' + (n % 10 ? labels[n % 10] : '')
}

function requiredNumber(level, n) {
  if (level === 2) return numeral(n) + '、'
  if (level === 3) return n + '、'
  if (level === 4) return '（' + n + '）'
  return String.fromCodePoint(0x245f + n) + '、'
}

function inRepository(path) {
  const rel = relative(root, path)
  return !isAbsolute(rel) && rel !== '..' && !rel.startsWith('..' + sep)
}

function verifyTarget(file, line, raw, code = false) {
  if (!code && /^(?:https?:|mailto:|#)/i.test(raw)) return
  const fail = text => report(file, line, text + ' ' + raw, code)
  let target
  try {
    target = decodeURIComponent(raw.split(/[?#]/, 1)[0])
  } catch {
    return fail('链接编码无效')
  }
  if (/^(?:[a-zA-Z][a-zA-Z0-9+.-]*:|[/\\])/.test(target)) return fail('仓库链接须使用相对路径')
  const full = resolve(code ? root : dirname(resolve(root, file)), target)
  if (!inRepository(full)) return fail('路径超出仓库范围')
  if (!existsSync(full)) return fail(code ? '找不到对应代码' : '本地链接不存在')
  if (!inRepository(realpathSync(full))) fail('链接目标位于仓库外')
}

function checkPage(path, special) {
  const file = relative(root, path).split(sep).join('/')
  const lines = readFileSync(path, 'utf8').replace(/^\uFEFF/, '').split(/\r?\n/)
  const formal = !special || /\/00-overview\.md$/.test(file)
  const behavior = /^docs\/(?:0[1-6]|1[01])-/.test(file) && !/\/00-overview\.md$/.test(file)
  let fence = ''
  let h1 = 0
  let last = 0
  let inIntro = false
  let intro = ''
  let listing = false
  let referenced = false
  const counts = [0, 0, 0, 0, 0, 0]
  checked++
  for (const [index, line] of lines.entries()) {
    const n = index + 1
    const flag = (text, soft = false) => report(file, n, text, soft)
    if (fence) {
      if (line.trim().startsWith(fence) && /^(`+|~+)$/.test(line.trim())) fence = ''
      continue
    }
    const block = /^\s*(`{3,}|~{3,})(.*)$/.exec(line)
    if (block) {
      fence = block[1]
      if (formal && !block[2].trim()) flag('代码块需标注语言', true)
      continue
    }
    const heading = /^(#{1,6})(?:\s+|(?=（))(.+)$/.exec(line)
    if (heading) {
      const level = heading[1].length
      inIntro = level === 1
      if (inIntro) h1++
      if (formal) {
        if (level > 5 || level > last + 1) flag('标题层级跳跃或超过五级', true)
        if (level >= 2 && level <= 5) {
          const expected = requiredNumber(level, ++counts[level])
          if (!heading[2].trim().startsWith(expected)) flag('标题应从“' + expected + '”开始', true)
        }
        counts.fill(0, level + 1)
        last = level
      }
    } else if (inIntro) {
      intro += line + '\n'
    }
    if (inIntro && /^> \*\*/.test(line)) listing = line.startsWith('> **对应代码**')
    // 示例内的 Markdown 链接不触发链接检查，源码路径按仓库根解析。
    if (formal) {
      const fromHeader = inIntro && listing && line.startsWith('>')
      const codePaths = fromHeader
        ? /`([a-zA-Z0-9_.\/-]+)`/g
        : /`((?:src|scripts|tests|web\/src|\.githooks|deploy)\/[a-zA-Z0-9_.\/-]+)`/g
      for (const match of line.matchAll(codePaths)) {
        if (fromHeader) referenced = true
        verifyTarget(file, n, match[1], true)
      }
    }
    const prose = line.replace(/`[^`]*`/g, '')
    for (const link of prose.matchAll(/\]\(\s*(?:<([^>]+)>|([^\s)]+))(?:\s+["'][^"']*["'])?\s*\)/g)) {
      verifyTarget(file, n, link[1] || link[2])
    }
    const ref = /^\s*\[[^\]]+\]:\s*<?([^\s>]+)/.exec(prose)
    if (ref) verifyTarget(file, n, ref[1])
  }
  if (fence) report(file, lines.length, '存在未闭合代码块')
  if (h1 !== 1) report(file, 1, '全文应只有一个一级标题')
  if (!formal) return
  const tag = name => intro.split('\n').find(line => line.startsWith('> **' + name + '**'))
  if (!/^> \*\*维护提示\*\*\s*—\s*\S/.test(tag('维护提示') ?? '')) report(file, 1, '缺少页首维护提示', true)
  const date = tag('最后验证')?.match(/^> \*\*最后验证\*\*\s*—\s*(\d{4}-\d\d-\d\d)\b/)?.[1]
  if (!date || !Number.isFinite(Date.parse(date)) || new Date(date).toISOString().slice(0, 10) !== date) {
    report(file, 1, '页首需填写有效的最后验证日期', true)
  }
  if (behavior && !referenced) {
    report(file, 1, '行为页需在对应代码中列出仓库相对路径', true)
  }
}

function walk(dir) {
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const path = resolve(dir, entry.name)
    const file = relative(root, path).split(sep).join('/')
    if (entry.name.startsWith('.')) continue
    const special = /^docs\/(?:07-inspired|09-archive|assets|08-progress\/releases)(?:\/|$)/.test(file)
    if (entry.isDirectory()) {
      if (entry.name === 'superpowers') report(file, 1, '实施计划应存入 09-archive/plans')
      else if (!special && !numbered.test(entry.name)) report(file, 1, '目录应使用两位序号和英文短横线命名')
      walk(path)
    } else if (entry.isFile() && /\.md$/i.test(entry.name)) {
      if (!special && !exceptions.has(file) && (!entry.name.endsWith('.md') || !numbered.test(entry.name.slice(0, -3)))) {
        report(file, 1, '文档应使用两位序号和英文短横线命名')
      }
      if (/^docs\/09-archive\/(?:plans|specs|sdd|04-production-observations)\//.test(file) &&
          !/^(?:README|\d{4}-\d\d-\d\d-[a-z0-9-]+)\.md$/.test(entry.name)) {
        report(file, 1, '归档快照须使用 YYYY-MM-DD-topic.md 命名')
      }
      checkPage(path, special)
    }
  }
}

for (const file of ['README.md', 'AGENTS.md', 'PROGRESS.md']) {
  const path = resolve(root, file)
  if (existsSync(path)) checkPage(path, false)
}
for (const file of exceptions) {
  if (!existsSync(resolve(root, file))) report(file, 1, '缺少文档中心或规范')
}
if (existsSync(docs)) walk(docs)
console.log(`GatePine 文档检查${strict ? '（严格）' : ''} · ${checked} 页 · ${errors} 个错误 · ${warnings} 条提示`)
if (errors) process.exitCode = 1
