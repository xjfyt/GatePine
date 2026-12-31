<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { ArrowUpRight, Gauge, Globe2, Info, Layers3, Pencil, Plus, Search, ShieldCheck, SlidersHorizontal, Trash2, UsersRound } from 'lucide-vue-next'
import Pager from './Pager.vue'
import SearchBar from './Search.vue'
import type { Context, Policy } from '../../types'
import Dialog from './Dialog.vue'
import PolicyHeaders from './PolicyHeaders.vue'
import PolicyCors from './PolicyCors.vue'
import PolicyConsumers from './PolicyConsumers.vue'
import {
  authConflict, consumerRows, consumerFields, ConsumerIssue, type ConsumerRow,
  corsConflict, corsDraft, corsFields, headerFields, headerRows, parseAddresses,
  policyOrigins, policyTerms, removesAiKey, type HeaderRow,
} from './PolicyRules'
import { checkNote } from '../net/resources'
import { usePage, matches, message } from './shared'

const props = defineProps<{ ctx: Context }>()
const config = computed(() => props.ctx.config)
const readOnly = computed(() => props.ctx.role === 'viewer')
const keyword = ref('')
const group = ref('')
const fields = [
  { id: 'access', icon: ShieldCheck, title: '访问控制', detail: 'IP 黑白名单与 API Key' },
  { id: 'consumers', icon: UsersRound, title: '业务调用方', detail: '独立凭据、额度与模型授权' },
  { id: 'limits', icon: Gauge, title: '流量限制', detail: '请求速率与正文大小' },
  { id: 'cors', icon: Globe2, title: '跨域 CORS', detail: '多来源、凭据与预检' },
  { id: 'headers', icon: SlidersHorizontal, title: '头改写', detail: '请求头和响应头' },
  { id: 'routes', icon: Layers3, title: '绑定路由', detail: '选择策略作用范围' },
]
const section = ref('access')
const shownRoutes = ref(50)
const dialog = ref<'edit'|'remove'>()
const sourceId = ref('')
const error = ref('')
const bound = ref<string[]>([])
const routeFilter = ref('')
const onlyBound = ref(false)
const request = ref<HeaderRow[]>([])
const response = ref<HeaderRow[]>([])
const ipText = ref('')
const denyText = ref('')
const consumers = ref<ConsumerRow[]>([])
const consumerIndex = ref(0)
const otherConsumers = computed(() => config.value.policies.reduce(
  (sum, p) => sum + (p.id === sourceId.value ? 0 : p.consumers?.length ?? 0), 0))
function blank(): Policy {
  return {
    id: '', allowIps: [], ratePerSecond: 0, maxBodyBytes: 0, apiKeyEnv: '',
    corsOrigin: '', requestHeaders: {}, responseHeaders: {},
  }
}
const form = ref(blank())
const noteSize = computed(() => [...(form.value.note ?? '')].length)
const cors = ref(corsDraft(form.value))

function features(p: Policy) {
  const origins = policyOrigins(p)
  const tags: { label: string; section: string }[] = []
  const add = (section:string, label:string) => tags.push({section, label})
  if (p.allowIps.length) add('access', 'IP 白名单')
  if (p.denyIps?.length) add('access', 'IP 黑名单')
  if (p.apiKeyEnv) add('access', 'API Key')
  if (p.consumers?.length) add('consumers', p.consumers.length + ' 个调用方')
  if (p.ratePerSecond) add('limits', p.ratePerSecond + ' 次/秒')
  if (p.maxBodyBytes) add('limits', '正文限制')
  if (origins.length) add('cors', origins[0] === '*' ? 'CORS · 所有来源' : 'CORS · ' + origins.length + ' 个来源')
  if (p.corsCredentials) add('cors', '允许凭据')
  if (Object.keys(p.requestHeaders).length) add('headers', '设置请求头')
  if (p.removeRequestHeaders?.length) add('headers', '删除请求头')
  if (Object.keys(p.responseHeaders).length) add('headers', '设置响应头')
  if (p.removeResponseHeaders?.length) add('headers', '删除响应头')
  return tags
}
const routesByPolicy = computed(() => {
  const refs = new Map<string, string[]>()
  for (const route of config.value.routes) {
    for (const id of route.policyIds) {
      if (!refs.has(id)) refs.set(id, [])
      refs.get(id)!.push(route.id)
    }
  }
  return refs
})
const catalog = computed(() => config.value.policies.map(policy => {
  const tags = features(policy)
  const routes = routesByPolicy.value.get(policy.id) ?? []
  const terms = [...policyTerms(policy), ...tags.map(tag => tag.label), ...routes]
  return { policy, tags, routes, terms }
}))
const rows = computed(() => catalog.value.filter(({ terms, routes }) =>
  (!group.value || group.value === (routes.length ? 'used' : 'unused')) &&
  (!keyword.value || matches(keyword.value, ...terms))
))
watch([routeFilter,onlyBound], () => { shownRoutes.value = 50 })
const eligible = computed(() => {
  const ids = new Set(config.value.listeners.filter(l => ['http', 'https'].includes(l.protocol)).map(l => l.id))
  return config.value.routes.filter(route => ids.has(route.listenerId))
})
const aiBound = computed(() => {
  const selected = new Set(bound.value)
  return eligible.value.some(r => r.action === 'ai' && selected.has(r.id))
})
const aliases = computed(() => {
  const selected = new Set(bound.value)
  return [...new Set((config.value.aiTargets ?? []).filter(t => selected.has(t.routeId)).map(t => t.alias))]
})
const options = computed(() => {
  const selected=onlyBound.value ? new Set(bound.value) : undefined
  return eligible.value.filter(r => (!selected || selected.has(r.id)) &&
    matches(routeFilter.value, r.id, r.note ?? '', r.host, r.pathPrefix, r.listenerId))
})

function open(source?: Policy, tab = 'access') {
  sourceId.value = source?.id || ''
  form.value = source ? { ...source } : blank()
  section.value = tab
  ipText.value = form.value.allowIps.join('\n')
  denyText.value = (form.value.denyIps ?? []).join('\n')
  consumers.value = consumerRows(form.value.consumers)
  consumerIndex.value = 0
  cors.value = corsDraft(form.value)
  if (!source && tab==='cors') cors.value.mode='specific'
  request.value = headerRows(form.value.requestHeaders, form.value.removeRequestHeaders)
  response.value = headerRows(form.value.responseHeaders, form.value.removeResponseHeaders)
  routeFilter.value = ''
  onlyBound.value = false
  shownRoutes.value = 50
  bound.value = [...(routesByPolicy.value.get(sourceId.value) || [])]
  error.value = ''
  dialog.value = 'edit'
}
function askRemove(id: string) {
  sourceId.value = id
  dialog.value = 'remove'
}
function remove() {
  const id = sourceId.value
  if (readOnly.value || routesByPolicy.value.has(id)) return
  config.value.policies = config.value.policies.filter(p => p.id !== id)
  dialog.value = undefined
  props.ctx.toast('策略已从草案移除', 'success')
}
watch([config, () => props.ctx.revision], () => { dialog.value = undefined })

function save() {
  if (readOnly.value) return
  const p = { ...form.value, id: sourceId.value || form.value.id }
  let tab = 'access'
  try {
    if (!/^[a-zA-Z0-9_.-]{1,64}$/.test(p.id) || ['.', '..'].includes(p.id))
      throw Error('标识仅支持 1–64 位英文字母、数字、点、横线及下划线，不能为 . 或 ..')
    const invalidNote = checkNote(p.note ?? '')
    if (invalidNote) throw Error(invalidNote)
    if (!p.note) delete p.note
    const index = config.value.policies.findIndex(item => item.id === p.id)
    if (index < 0 && config.value.policies.length >= 4096) throw Error('策略数量已达 4096 项上限')
    if (index >= 0 && !sourceId.value) throw Error('已存在同名策略')
    p.allowIps = parseAddresses(ipText.value, 'IP 白名单')
    p.denyIps = parseAddresses(denyText.value, 'IP 黑名单')
    if (p.apiKeyEnv && !/^GATEPINE_KEY_[A-Z0-9_]{1,115}$/.test(p.apiKeyEnv)) throw Error('密钥引用应以 GATEPINE_KEY_ 开头，仅限大写字母、数字和下划线，最多 128 位')
    tab = 'consumers'
    if (consumers.value.length)
      p.consumers = consumerFields(consumers.value, p.apiKeyEnv, otherConsumers.value)
    else delete p.consumers
    tab = 'limits'
    if (!Number.isInteger(p.ratePerSecond) || p.ratePerSecond < 0 || p.ratePerSecond > 1000000) throw Error('每秒请求数需为 0–1000000 的整数')
    if (!Number.isSafeInteger(p.maxBodyBytes) || p.maxBodyBytes < 0 || p.maxBodyBytes > 17179869184) throw Error('正文上限需为非负整数，最多 16 GiB')
    tab = 'cors'
    Object.assign(p, corsFields(cors.value))
    tab = 'headers'
    const upstream = headerFields(request.value, '请求头')
    const downstream = headerFields(response.value, '响应头')
    p.requestHeaders = upstream.set
    p.responseHeaders = downstream.set
    if (upstream.remove.length) p.removeRequestHeaders = upstream.remove
    else delete p.removeRequestHeaders
    if (downstream.remove.length) p.removeResponseHeaders = downstream.remove
    else delete p.removeResponseHeaders
    if (!features(p).length) { tab = section.value; throw Error('请至少配置一项策略规则') }
    tab = 'routes'
    const selected = new Set(bound.value)
    const policies = new Map(config.value.policies.map(item => [item.id, item]))
    const checked = new Set<string>()
    for (const route of eligible.value) {
      if (removesAiKey(route,policies,p,selected.has(route.id))) {
        if (selected.has(route.id)) tab='access'
        throw Error('AI 路由 '+route.id+' 需要 API Key 或业务调用方。请保留鉴权规则或调整路由绑定。')
      }
      if (!selected.has(route.id)) continue
      const existing = route.policyIds.filter(id => id !== p.id)
      if (existing.length >= 16) throw Error('路由 ' + route.id + ' 最多可绑定 16 项策略')
      for (const id of existing) {
        const rule = policies.get(id)
        if (!rule || checked.has(id)) continue
        checked.add(id)
        if (authConflict(p, rule))
          throw Error('路由 ' + route.id + ' 的策略 ' + id + ' 已设置鉴权。每条路由只能使用一组调用方或同一 API Key。')
        if (corsConflict(p, rule))
          throw Error('路由 ' + route.id + ' 的策略 ' + id + ' 的跨域规则不同，请先统一设置')
      }
    }
    if (index >= 0) config.value.policies[index] = p
    else config.value.policies.push(p)
    for (const route of eligible.value) {
      const included = route.policyIds.includes(p.id)
      if (selected.has(route.id) && !included) route.policyIds.push(p.id)
      if (!selected.has(route.id) && included) route.policyIds = route.policyIds.filter(id => id !== p.id)
    }
    dialog.value = undefined
    props.ctx.toast('策略已加入草案，发布后生效', 'success')
  } catch (e) {
    if (e instanceof ConsumerIssue) consumerIndex.value = e.index
    section.value = tab
    error.value = message(e)
  }
}
const { page, visible } = usePage(keyword, group)
</script>

<template>
  <div class="ops-card">
    <SearchBar v-model="keyword" local placeholder="搜索策略、备注、头名称或路由">
      <template #filters>
        <select v-model="group" aria-label="绑定状态">
          <option value="">全部策略</option><option value="used">已绑定</option><option value="unused">未绑定</option>
        </select>
      </template>
      <button v-if="!readOnly" type="button" class="op-btn primary" @click="open()"><Plus :size="16" />新建策略</button>
    </SearchBar>
    <div v-if="rows.length" class="ops-scroll op-mobile-list">
      <table>
        <thead><tr><th>策略标识</th><th>已配置规则</th><th>绑定路由</th><th>操作</th></tr></thead>
        <tbody>
          <tr v-for="{ policy, tags, routes } in visible(rows)" :key="policy.id">
            <td class="policy-name">
              <strong class="op-title"><ShieldCheck :size="15"/>{{ policy.id }}</strong>
              <span v-if="policy.note" class="ops-tip policy-note" :title="policy.note">{{ policy.note }}</span>
            </td>
            <td><div class="op-chips">
              <button v-for="tag in tags" :key="tag.label" type="button" class="op-tag policy-rule"
                :aria-label="policy.id + ' · ' + tag.label" @click="open(policy,tag.section)">{{ tag.label }}</button>
              <span v-if="!tags.length">—</span>
            </div></td>
            <td><button type="button" class="op-btn compact" :class="{ 'policy-bound':routes.length }" :title="routes.slice(0, 8).join('、') + (routes.length > 8 ? ' …' : '')" @click="open(policy,'routes')">
              <Layers3 :size="14" />{{ routes.length ? routes.length + ' 条路由' : '未绑定' }}
            </button></td>
            <td>
              <div class="op-actions">
                <button class="op-btn compact" type="button" @click="open(policy)"><Pencil v-if="!readOnly" :size="13" />{{ readOnly ? '查看' : '编辑' }}</button>
                <button v-if="!readOnly" type="button" class="op-icon danger" :aria-label="'移除 ' + policy.id" title="移除" @click="askRemove(policy.id)"><Trash2 :size="15" /></button>
              </div>
            </td>
          </tr>
        </tbody>
      </table>
    </div>
    <div v-else-if="keyword || group" class="ops-empty">
      <Search :size="26" /><strong>没有匹配的策略</strong>
      <button class="op-btn" type="button" @click="keyword = ''; group = ''">清空筛选</button>
    </div>
    <div v-else class="ops-empty">
      <ShieldCheck :size="28" /><strong>尚未配置路由策略</strong>
      <span>为多个 HTTP 或 HTTPS 路由复用同一组规则。</span>
      <div v-if="!readOnly" class="policy-starters">
        <button v-for="tab in fields.slice(0,4)" :key="tab.id" type="button" class="policy-start" @click="open(undefined,tab.id)">
          <component :is="tab.icon" class="policy-start-icon" :size="18" />
          <strong>{{ tab.title }}</strong>
          <span>{{ tab.detail }}</span>
          <ArrowUpRight class="policy-start-arrow" :size="15" aria-hidden="true" />
        </button>
      </div>
    </div>
    <Pager v-model="page" :count="rows.length" />
  </div>

  <Dialog v-if="dialog === 'edit'" wide :icon="ShieldCheck" :title="readOnly ? '策略详情' : sourceId ? '编辑策略' : '新建策略'"
    :subtitle="readOnly ? '当前策略绑定了 ' + bound.length + ' 条路由。' : '保存到草案后，变更将在发布时应用到所有绑定路由。'"
    :submit="readOnly ? undefined : '保存到草案'" :error="error" @submit="save" @close="dialog = undefined">
    <div class="ops-grid">
      <label>策略标识<input v-model.trim="form.id" :readonly="readOnly || !!sourceId" maxlength="64" placeholder="portal-access"></label>
      <label v-if="!readOnly || form.note">
        <span class="note-label">策略备注<span v-if="!readOnly" :class="{over:noteSize > 512}">{{ noteSize }} / 512</span></span>
        <input v-model="form.note" aria-label="策略备注" :readonly="readOnly" placeholder="例如，订单服务仅允许办公网访问">
      </label>
    </div>
    <div class="policy-tabs" role="group" aria-label="策略设置">
      <button v-for="tab in fields" :key="tab.id" type="button" :aria-pressed="section === tab.id"
        @click="section = tab.id"><component :is="tab.icon" :size="14" />{{ tab.title }}{{ tab.id === 'routes' ? ' · ' + bound.length : '' }}</button>
    </div>
    <template v-if="section === 'access'">
      <div class="ops-grid">
        <label>IP 白名单
          <textarea v-model="ipText" :readonly="readOnly" :spellcheck="false" rows="4" placeholder="192.168.10.0/24&#10;2001:db8::1"></textarea>
          <span class="ops-tip">留空时接受黑名单以外的全部地址。</span>
        </label>
        <label>IP 黑名单
          <textarea v-model="denyText" :readonly="readOnly" :spellcheck="false" rows="4" placeholder="192.168.10.8&#10;2001:db8::8"></textarea>
          <span class="ops-tip">拒绝匹配的地址，优先于白名单。</span>
        </label>
      </div>
      <div class="policy-tip"><Info :size="15"/><span>默认使用直连 IP。监听器信任前置代理时，按解析出的来源 IP 判定。每行一个 IPv4、IPv6 或 CIDR，每份清单最多 256 项。服务上的访问限制仍然生效。</span></div>
      <button v-if="consumers.length" type="button" class="op-btn" @click="section = 'consumers'">
        <UsersRound :size="15" />查看 {{ consumers.length }} 个业务调用方<ArrowUpRight :size="14" />
      </button>
      <label v-else>API Key 环境变量
        <input v-model.trim="form.apiKeyEnv" :readonly="readOnly" placeholder="GATEPINE_KEY_PORTAL" maxlength="128" :spellcheck="false">
        <span class="ops-tip">只填服务器环境变量名。客户端使用 X-API-Key，AI 路由也可用 Bearer。需分别授权时，请在「业务调用方」中配置。</span>
      </label>
    </template>
    <PolicyConsumers v-else-if="section === 'consumers'" v-model:index="consumerIndex"
      v-model:single="form.apiKeyEnv" :rows="consumers" :others="otherConsumers" :aliases="aliases" :read-only="readOnly"/>
    <template v-else-if="section === 'limits'">
      <div class="ops-grid">
        <label>每秒请求数<input v-model.number="form.ratePerSecond" type="number" min="0" step="1" :readonly="readOnly"></label>
        <label>正文上限（字节）<input v-model.number="form.maxBodyBytes" type="number" min="0" step="1" :readonly="readOnly"></label>
      </div>
      <p class="ops-tip">同一策略绑定的路由共享每秒配额。正文上限作用于单个请求。填 0 表示不限。</p>
    </template>
    <PolicyCors v-else-if="section === 'cors'" :draft="cors" :read-only="readOnly"/>
    <template v-else-if="section === 'headers'">
      <div class="policy-tip"><Info :size="15"/><span>设置会覆盖原值，删除会清除全部同名值。请求头、响应头各可设置 32 项、删除 32 项。每个方向的名称不能重复，大小写视为相同。</span></div>
      <PolicyHeaders label="请求头" :rows="request" :read-only="readOnly" />
      <p v-if="request.length && aiBound" class="ops-tip">已绑定 AI 路由。网关会为模型供应商重新构造请求头，此处添加的自定义头不会传给供应商。</p>
      <PolicyHeaders label="响应头" :rows="response" :read-only="readOnly" />
      <p class="ops-tip">仅配置非敏感字段。请勿填写密钥、Cookie 或协议控制头。</p>
    </template>
    <template v-else>
      <span class="ops-tip">仅 HTTP 与 HTTPS 可用。新策略追加至已选路由的末尾，头改写按绑定顺序执行。</span>
      <div class="policy-tools">
        <div class="policy-filter">
          <Search :size="15" aria-hidden="true" />
          <input v-model="routeFilter" type="search" aria-label="搜索路由" placeholder="搜索路由、备注、域名、路径或监听器">
        </div>
        <label class="op-check"><input type="checkbox" v-model="onlyBound">只看已选</label>
      </div>
      <div class="policy-routes">
        <label class="op-check" v-for="r in options.slice(0, shownRoutes)" :key="r.id">
          <input v-model="bound" type="checkbox" :value="r.id" :disabled="readOnly">
          <span><strong>{{ r.id }}</strong><small v-if="r.note">{{ r.note }}</small><small>{{ r.listenerId }} · {{ r.host }}{{ r.pathPrefix }}</small></span>
          <b class="op-tag" v-if="r.action==='ai'">AI</b>
        </label>
        <button v-if="shownRoutes < options.length" type="button" class="op-btn compact" @click="shownRoutes += 50">
          继续显示 · 还有 {{ options.length - shownRoutes }} 条
        </button>
        <span v-if="!options.length" class="ops-tip">{{ eligible.length ? '没有匹配的路由' : '尚无可用的 HTTP 或 HTTPS 路由，可先保存策略。' }}</span>
      </div>
    </template>
  </Dialog>
  <Dialog v-if="dialog === 'remove'" danger :title="routesByPolicy.has(sourceId) ? '策略仍在使用' : '移除策略'"
    :submit="routesByPolicy.has(sourceId) ? undefined : '移除策略'" @submit="remove" @close="dialog = undefined">
    <p v-if="routesByPolicy.has(sourceId)">请先在「绑定路由」中解绑 {{ routesByPolicy.get(sourceId)?.join('、') }}，再移除 {{ sourceId }}。</p>
    <p v-else>确认从草案移除策略「{{ sourceId }}」？本次修改将在发布后生效。</p>
  </Dialog>
</template>

<style scoped>
.policy-tip {display:flex;align-items:flex-start;gap:8px;background:var(--hover);padding:11px 13px;font-size:12px;color:var(--navy);line-height:1.65;border-radius:8px}
.policy-tip svg {margin-top:2px}
.ops-grid textarea {font-family:ui-monospace,Consolas,monospace;line-height:1.65}
.op-btn.policy-bound { color:var(--blue); background:var(--hover); border-color:var(--line) }
.op-btn.policy-bound:hover { background:var(--soft); border-color:#b8cdf5 }
.note-label {display:flex;align-items:center;justify-content:space-between}
.note-label span {font-weight:400;color:var(--muted);font-size:12px;font-variant-numeric:tabular-nums}
.note-label .over {color:var(--danger)}
.policy-name {min-width:155px;max-width:320px}
.policy-note {display:-webkit-box;-webkit-box-orient:vertical;-webkit-line-clamp:2;overflow:hidden;white-space:normal;margin:4px 0 0 24px}
.policy-rule {transition:color .15s,background .15s}
.policy-rule:is(:hover,:focus-visible) {color:var(--blue);background:#e2ecff}
.policy-starters { display:grid; grid-template-columns:repeat(4,minmax(0,1fr)); gap:12px; width:min(100%,764px); margin-top:14px }
@container ops (max-width:800px) {
  .policy-starters {grid-template-columns:repeat(2,minmax(0,1fr));max-width:490px}
}
.policy-start {
  position:relative; min-width:0; display:grid; justify-items:start; justify-content:start; gap:4px;
  border:1px solid var(--line); background:var(--panel); color:var(--blue); text-align:left;
  border-radius:12px; padding:16px; box-shadow:var(--shadow)
}
.policy-start-icon { box-sizing:content-box; padding:8px; background:var(--soft); border-radius:9px; margin-bottom:8px }
.policy-start-arrow { position:absolute; right:14px; top:15px; color:var(--muted) }
.policy-start:is(:hover,:focus-visible) { background:var(--hover); border-color:#b8cdf5; box-shadow:0 3px 12px #2359ce0c }
.policy-start:is(:hover,:focus-visible) .policy-start-arrow { color:var(--blue) }
.policy-start strong { font-size:14px; color:var(--text) }
.policy-start span, .policy-routes small { color:var(--muted); font-size:12px }
.policy-tabs { display:flex; flex-wrap:wrap; gap:4px; padding:4px; background:var(--bg); border:1px solid var(--subline); border-radius:10px }
.policy-tabs button { flex:1; color:var(--muted); font-size:13px; gap:5px; white-space:nowrap; padding:8px; border-radius:7px }
.policy-tabs button:hover { color:var(--navy) }
.policy-tabs button[aria-pressed=true] { color:var(--blue); background:var(--panel); box-shadow:0 1px 4px #153a8417; font-weight:600 }
.policy-tools {display:flex;align-items:center;gap:14px}
.policy-filter { position:relative;flex:1;min-width:0 }
.policy-filter > svg { position:absolute; left:11px; top:50%; transform:translateY(-50%); color:var(--muted); pointer-events:none }
.policy-filter input[type=search] { padding-left:34px }
.policy-routes { max-height:270px; overflow:auto; display:grid; gap:8px }
.policy-routes label { display:flex; align-items:center; gap:12px; padding:10px 12px; border:1px solid var(--line); border-radius:8px; cursor:pointer }
.policy-routes label:has(:disabled) { cursor:default }
.policy-routes label:has(:enabled):hover { background:var(--hover) }
.policy-routes label:has(:checked) { color:var(--navy); background:var(--soft); border-color:#b8cdf5 }
.policy-routes input[type=checkbox] { width:16px; height:16px; flex:none; accent-color:var(--blue) }
.policy-routes span { display:grid; gap:2px; overflow-wrap:anywhere;min-width:0 }
.policy-routes .op-tag {margin-left:auto;background:#edf2ff;color:var(--blue)}
@container ops (max-width:620px) {
  .policy-starters { grid-template-columns:1fr; gap:8px }
  .policy-start { grid-template-columns:auto 1fr auto; align-items:center; padding:12px; gap:0 10px }
  .policy-start-icon { grid-row:span 2; margin:0 }
  .policy-start-arrow { position:static; grid-column:3; grid-row:1 / span 2 }
  .policy-tabs button {flex:1 1 29%;font-size:12px;padding:7px 4px;gap:3px}
}
@media(max-width:680px) {
  .policy-tabs { display:grid; grid-template-columns:repeat(3,minmax(0,1fr)) }
  .policy-tabs button { padding:8px 2px; font-size:12px; gap:3px }
}
@media(max-width:380px) {
  .policy-tabs button svg { display:none }
}
@container ops (max-width:760px) {
  .ops-scroll td:first-child {grid-column:1/3}
  .ops-scroll td:nth-child(2) {grid-column:1/3}
  .ops-scroll td:last-child {justify-self:end}
}
</style>
