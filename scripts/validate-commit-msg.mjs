#!/usr/bin/env node
import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

const allowed = new Set('feat fix hotfix refactor arch perf security docs ops infra chore research ai revert test build'.split(' '))
const labels = ['原因', '事项', '关联', '改动', '验证']
const chinese = /\p{Script=Han}/u

export function checkCommit(input) {
  const errors = []
  const lines = input.replace(/^\uFEFF/, '').split(/\r?\n/).filter(line => !/^#/.test(line))
  const title = lines.shift()?.trim() ?? ''
  if (/^Merge (?:branch |pull request |remote-tracking branch )/.test(title)) return errors
  const parts = /^([a-z]+)\(([\w./-]+)\): (.+)$/.exec(title)
  if (!parts || !allowed.has(parts[1])) errors.push('标题需要合法的 type(scope): 中文摘要')
  const summary = parts?.[3].trim() ?? ''
  if (!chinese.test(summary) || /[。.！!]$/.test(summary) || /^(修改|更新|调整|优化|完善)$/.test(summary)) {
    errors.push('用中文写明涉及的模块和结果，结尾不加句号')
  }
  if (lines[0]?.trim()) errors.push('标题和正文之间空一行')
  const sections = new Map()
  let section = ''
  let trailers = false
  for (const raw of lines) {
    const line = raw.trim()
    if (!line) continue
    if (/^Co-Authored-By:/i.test(line)) {
      trailers = true
      if (!/^Co-Authored-By:\s+[^<>\s]/i.test(line)) errors.push('协作者署名需填写真实名称')
      continue
    }
    if (trailers) {
      errors.push('协作者署名应放在正文最后')
      break
    }
    const heading = /^(原因|事项|关联|改动|验证)：(.*)$/.exec(line)
    if (heading) {
      section = heading[1]
      if (section !== labels[sections.size]) errors.push('正文依次填写原因、事项、关联、改动、验证，不能重复')
      sections.set(section, heading[2].trim() ? [heading[2].trim()] : [])
    } else if (section) {
      sections.get(section).push(line)
    } else {
      errors.push('正文从“原因：”开始')
      break
    }
  }
  for (const name of labels) {
    if (!sections.get(name)?.length) errors.push('缺少“' + name + '”的内容')
  }
  if (!chinese.test(sections.get('原因')?.join('') ?? '')) errors.push('用中文说明原因')
  if (!sections.get('改动')?.some(line => /^-\s+\S/.test(line) && chinese.test(line))) {
    errors.push('改动部分至少需要一条中文列表项，格式为 - 模块：具体变化')
  }
  return errors
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const issues = checkCommit(readFileSync(process.argv[2] ?? 0, 'utf8'))
  if (issues.length) {
    console.error('提交说明不符合 docs/00-doc-rules.md 第八节。')
    for (const issue of new Set(issues)) console.error('  - ' + issue)
    process.exitCode = 1
  }
}
