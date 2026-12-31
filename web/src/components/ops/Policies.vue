<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { ArrowUpRight, Gauge, Globe2, Info, Layers3, Pencil, Plus, Search, ShieldCheck, SlidersHorizontal, Trash2 } from 'lucide-vue-next'
import Pager from './Pager.vue'
import SearchBar from './Search.vue'
import type { Context, Policy } from '../../types'
import Dialog from './Dialog.vue'
import PolicyHeaders from './PolicyHeaders.vue'
import PolicyCors from './PolicyCors.vue'
import { corsConflict, corsDraft, corsFields, parseAddresses, policyOrigins, removesAiKey } from './PolicyRules'
import { usePage, matches, message } from './shared'

const props = defineProps<{ ctx: Context }>()
const config = computed(() => props.ctx.config)
const readOnly = computed(() => props.ctx.role === 'viewer')
const keyword = ref('')
const group = ref('')
const fields = [
  { id: 'access', icon: ShieldCheck, title: '访问控制', detail: 'IP 黑白名单与 API Key' },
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
type HeaderRow = { name: string; value: string }
const request = ref<HeaderRow[]>([])
const response = ref<HeaderRow[]>([])
const ipText = ref('')
const denyText = ref('')
function blank(): Policy {
  return {
    id: '', allowIps: [], ratePerSecond: 0, maxBodyBytes: 0, apiKeyEnv: '',
    corsOrigin: '', requestHeaders: {}, responseHeaders: {},
  }
}
const form = ref(blank())
const cors = ref(corsDraft(form.value))

function features(p: Policy) {
  const origins = policyOrigins(p)
  return [
    p.allowIps.length && 'IP 白名单', p.denyIps?.length && 'IP 黑名单', p.apiKeyEnv && 'API Key',
    p.ratePerSecond && p.ratePerSecond + ' 次/秒', p.maxBodyBytes && '正文限制',
    origins.length && (origins[0] === '*' ? 'CORS · 所有来源' : 'CORS · ' + origins.length + ' 个来源'),
    p.corsCredentials && '允许凭据', Object.keys(p.requestHeaders).length && '请求头',
    Object.keys(p.responseHeaders).length && '响应头',
  ].filter((v): v is string => typeof v === 'string' && !!v)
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
const rows = computed(() => config.value.policies.map(policy => ({
  policy, tags: features(policy), routes: routesByPolicy.value.get(policy.id) || [],
})).filter(({ policy, tags, routes }) =>
  (!group.value || group.value === (routes.length ? 'used' : 'unused')) &&
  matches(keyword.value, policy.id, policy.apiKeyEnv, ...tags, ...routes, ...policyOrigins(policy), ...policy.allowIps, ...(policy.denyIps ?? []))
))
watch([routeFilter,onlyBound], () => { shownRoutes.value = 50 })
const eligible = computed(() => {
  const ids = new Set(config.value.listeners.filter(l => ['http', 'https'].includes(l.protocol)).map(l => l.id))
  return config.value.routes.filter(route => ids.has(route.listenerId))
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
  const pairs = (headers: Record<string, string>) => Object.entries(headers).map(([name, value]) => ({ name, value }))
  denyText.value = (form.value.denyIps ?? []).join('\n')
  cors.value = corsDraft(form.value)
  if (!source && tab==='cors') cors.value.mode='specific'
  request.value = pairs(form.value.requestHeaders)
  response.value = pairs(form.value.responseHeaders)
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

function headers(rows: HeaderRow[], label: string) {
  if (rows.length > 32) throw Error(label + '最多 32 项')
  const map = new Map<string, string>()
  for (const row of rows) {
    const name = row.name.toLowerCase()
    if (name.length > 128 || !/^[!#$%&'*+.^_|\x60~\w-]+$/.test(name)) throw Error(label + '名称无效')
    if (map.has(name)) throw Error(label + '名称重复，请检查 ' + name)
    if (['host', 'content-length', 'connection', 'transfer-encoding', 'upgrade', 'authorization',
      'cookie', 'set-cookie', 'x-api-key', 'proxy-authorization', 'proxy-authenticate', 'proxy-connection',
      'trailer', 'keep-alive', 'te', 'expect', 'forwarded', 'x-real-ip', 'vary'].includes(name)
      || name.startsWith('x-forwarded-') || name.startsWith('access-control-')) throw Error('不能改写 ' + name)
    if (new TextEncoder().encode(row.value).length > 4096) throw Error(label + '值不能超过 4096 字节')
    if (/[\x00-\x08\x0a-\x1f\x7f]/.test(row.value)) throw Error(label + '值包含无效字符')
    map.set(name, row.value)
  }
  return Object.fromEntries(map)
}
function save() {
  if (readOnly.value) return
  const p = { ...form.value, id: sourceId.value || form.value.id }
  let tab = 'access'
  try {
    if (!/^[a-zA-Z0-9_.-]{1,64}$/.test(p.id) || ['.', '..'].includes(p.id))
      throw Error('标识仅支持 1–64 位英文字母、数字、点、横线及下划线，不能为 . 或 ..')
    const index = config.value.policies.findIndex(item => item.id === p.id)
    if (index < 0 && config.value.policies.length >= 4096) throw Error('策略数量已达 4096 项上限')
    if (index >= 0 && !sourceId.value) throw Error('已存在同名策略')
    p.allowIps = parseAddresses(ipText.value, 'IP 白名单')
    p.denyIps = parseAddresses(denyText.value, 'IP 黑名单')
    if (p.apiKeyEnv && !/^GATEPINE_KEY_[A-Z0-9_]{1,115}$/.test(p.apiKeyEnv)) throw Error('密钥引用应以 GATEPINE_KEY_ 开头，仅限大写字母、数字和下划线，最多 128 位')
    tab = 'limits'
    if (!Number.isInteger(p.ratePerSecond) || p.ratePerSecond < 0 || p.ratePerSecond > 1000000) throw Error('每秒请求数需为 0–1000000 的整数')
    if (!Number.isSafeInteger(p.maxBodyBytes) || p.maxBodyBytes < 0 || p.maxBodyBytes > 17179869184) throw Error('正文上限需为非负整数，最多 16 GiB')
    tab = 'cors'
    Object.assign(p, corsFields(cors.value))
    tab = 'headers'
    p.requestHeaders = headers(request.value, '请求头')
    p.responseHeaders = headers(response.value, '响应头')
    if (!features(p).length) { tab = section.value; throw Error('请至少配置一项策略规则') }
    tab = 'routes'
    const selected = new Set(bound.value)
    const policies = new Map(config.value.policies.map(item => [item.id, item]))
    const checked = new Set<string>()
    for (const route of eligible.value) {
      if (removesAiKey(route,policies,p,selected.has(route.id))) {
        if (selected.has(route.id)) tab='access'
        throw Error('AI 路由 '+route.id+' 至少需要一项 API Key 策略，请保留密钥引用或先绑定另一项鉴权策略。')
      }
      if (!selected.has(route.id)) continue
      const existing = route.policyIds.filter(id => id !== p.id)
      if (existing.length >= 16) throw Error('路由 ' + route.id + ' 最多可绑定 16 项策略')
      for (const id of existing) {
        const rule = policies.get(id)
        if (!rule || checked.has(id)) continue
        checked.add(id)
        if (p.apiKeyEnv && rule.apiKeyEnv && rule.apiKeyEnv !== p.apiKeyEnv)
          throw Error('路由 ' + route.id + ' 的策略 ' + id + ' 已指定另一 API Key')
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
    section.value = tab
    error.value = message(e)
  }
}
const { page, visible } = usePage(keyword, group)
</script>

<template>
  <div class="ops-card">
    <SearchBar v-model="keyword" local placeholder="搜索策略、规则或路由">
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
            <td><strong class="op-title"><ShieldCheck :size="15"/>{{ policy.id }}</strong></td>
            <td><div class="op-chips"><span v-for="tag in tags" :key="tag" class="op-tag">{{ tag }}</span><span v-if="!tags.length">—</span></div></td>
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
        <button v-for="tab in fields.slice(0,3)" :key="tab.id" type="button" class="policy-start" @click="open(undefined,tab.id)">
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
    subtitle="策略保存到草案，发布后生效。"
    :submit="readOnly ? undefined : '保存到草案'" :error="error" @submit="save" @close="dialog = undefined">
    <label>策略标识<input v-model.trim="form.id" :readonly="readOnly || !!sourceId" maxlength="64" placeholder="portal-access"></label>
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
      <div class="policy-tip"><Info :size="15"/><span>按直连客户端 IP 判定。每行一个 IPv4、IPv6 或 CIDR，每份清单最多 256 项。服务上的访问限制仍然生效。</span></div>
      <label>API Key 环境变量
        <input v-model.trim="form.apiKeyEnv" :readonly="readOnly" placeholder="GATEPINE_KEY_PORTAL" maxlength="128" :spellcheck="false">
        <span class="ops-tip">只填服务器环境变量名。客户端使用 X-API-Key，AI 路由也可改用 Bearer。普通路由留空时关闭此项校验。</span>
      </label>
    </template>
    <template v-else-if="section === 'limits'">
      <div class="ops-grid">
        <label>每秒请求数<input v-model.number="form.ratePerSecond" type="number" min="0" step="1" :readonly="readOnly"></label>
        <label>正文上限（字节）<input v-model.number="form.maxBodyBytes" type="number" min="0" step="1" :readonly="readOnly"></label>
      </div>
      <p class="ops-tip">同一策略绑定的路由共享每秒配额。正文上限作用于单个请求。填 0 表示不限。</p>
    </template>
    <PolicyCors v-else-if="section === 'cors'" :draft="cors" :read-only="readOnly"/>
    <template v-else-if="section === 'headers'">
      <PolicyHeaders label="请求头改写" :rows="request" :read-only="readOnly" />
      <PolicyHeaders label="响应头改写" :rows="response" :read-only="readOnly" />
      <p class="ops-tip">仅配置非敏感字段。禁止填写密钥、Cookie 等凭据与协议控制头。</p>
    </template>
    <template v-else>
      <span class="ops-tip">仅 HTTP 与 HTTPS 可用。新策略追加至已选路由的末尾，同名头按顺序覆盖。</span>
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
.policy-starters { display:grid; grid-template-columns:repeat(3,minmax(0,1fr)); gap:12px; width:min(100%,588px); margin-top:14px }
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
@container ops (max-width:760px) {
  .ops-scroll td:first-child {grid-column:1/3}
  .ops-scroll td:nth-child(2) {grid-column:1/3}
  .ops-scroll td:last-child {justify-self:end}
}
</style>
