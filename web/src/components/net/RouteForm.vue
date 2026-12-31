<script setup lang="ts">
import { computed, defineAsyncComponent, reactive, ref, watch } from 'vue'
import { ArrowRightLeft, BrainCircuit, ChevronDown, CornerUpRight, Files, GitFork, GitMerge, KeyRound, Network, Route as RouteIcon, ShieldCheck, SlidersHorizontal } from 'lucide-vue-next'
import type { Context, Policy, Route } from '../../types'
import { address, affinityIssue, aiApiPath, checkId, checkNote, consumerPolicies, httpService, prepareRoutePolicy, routeOptions, validSite } from './resources'
import { affinityLabel } from './affinity'
import { aggregateHostIssue, aggregateOptions, aggregatePathIssue, blankAggregate } from './Aggregate'
import { routePolicyIssue } from '../ops/PolicyRules'
import TrafficSplit from './TrafficSplit.vue'
import RouteAffinity from './RouteAffinity.vue'
import { tasks, operations } from '../ai/targets'
import {
  checkPrefix, exampleRewrite, readPairs, redirectIssue, redirectOptions, writePairs, type PrefixMode
} from './pairs'

const AggregateForm = defineAsyncComponent(() => import('./AggregateForm.vue'))
const props = defineProps<{ ctx: Context, initial?: Route, site?: Route }>()
const emit = defineEmits<{ save: [value: Route, policy?: Policy], cancel: [] }>()
const config = computed(() => props.ctx.config)
const blank = (): Route => ({
  id: '', listenerId: props.site?.listenerId || config.value.listeners[0]?.id || '', host: props.site?.host || '', pathPrefix: '/',
  methods: [], headers: {}, query: {}, priority: 0, action: 'proxy', serviceId: '',
  note: '', rewritePrefix: '', redirectCode: 0, stripPrefix: false, mount: '', spa: false, redirect: '', policyIds: [], idleSeconds: 0
})
const draft = reactive<Route>(props.initial ? JSON.parse(JSON.stringify(props.initial)) : blank())
if (draft.action === 'aggregate') draft.aggregate ??= blankAggregate()
const rollout = ref(Boolean(draft.canaryServiceId))
draft.canaryServiceId ||= ''
draft.canaryPercent ||= 10
const note = ref(draft.note || '')
const rewrite = ref(draft.rewritePrefix || '')
const mode = ref<PrefixMode>(rewrite.value ? 'replace' : draft.stripPrefix ? 'strip' : 'keep')
const code = ref(draft.redirectCode ?? 0)
const rewriteIssue = computed(() => mode.value === 'replace' ? checkPrefix(rewrite.value) : '')
const noteIssue = computed(() => checkNote(note.value))
const methods = ref(draft.methods.join(', '))
const headers = ref(writePairs(draft.headers))
const query = ref(Object.entries(draft.query).map(([key, value]) => key + '=' + value).join('\n'))
const advanced = ref(Boolean(headers.value || query.value || methods.value || draft.priority))
const error = ref('')
const listener = computed(() => config.value.listeners.find(l => l.id === draft.listenerId))
const protocol = computed(() => listener.value?.protocol)
const http = computed(() => ['http', 'https'].includes(protocol.value || ''))
const tls = computed(() => protocol.value === 'tls')
const services = computed(() => config.value.services.filter(s => http.value
  ? httpService(s)
  : s.protocol === (tls.value ? 'tcp' : protocol.value)))
const target = computed(() => services.value.find(s => s.id === draft.serviceId))
const action = computed(() => http.value ? draft.action : 'proxy')
// Changing a target keeps the user's intent visible until they resolve it.
// Leaving the action, including via a listener change, clears the opt-in.
watch(action, next => {
  if (next !== 'redirect') delete draft.redirectKeepQuery
}, { flush:'sync' })
const keepAllowed = computed(() => !redirectIssue(draft.redirect, code.value, true))
const redirectError = computed(() => action.value === 'redirect' && (draft.redirect || draft.redirectKeepQuery)
  ? redirectIssue(draft.redirect, code.value, draft.redirectKeepQuery) : '')
const aggregating = computed(() => action.value === 'aggregate')
const detached = computed(() => !aggregating.value && !!draft.aggregate &&
  (!!props.initial?.aggregate || draft.aggregate.sources.some(s => s.name || s.serviceId || s.path)))
const hostIssue = computed(() => aggregating.value ? aggregateHostIssue(draft.host, validSite) : '')
const prefixIssue = computed(() => aggregating.value ? aggregatePathIssue(draft.pathPrefix) : checkPrefix(draft.pathPrefix))
const incompatibleMatch = computed(() => aggregating.value && Boolean(headers.value.trim() || query.value.trim() ||
  (methods.value.trim() && methods.value.trim().toUpperCase() !== 'GET')))
const consumers = computed(() => consumerPolicies(config.value))
const groupingIssue = computed(() => affinityIssue(draft, http.value, rollout.value, consumers.value))
const exact = computed(() => aggregating.value || (http.value && action.value !== 'ai' && !!draft.exactPath))
const candidates = computed(() => services.value.filter(s => s.id !== draft.serviceId))
const canary = computed(() => candidates.value.find(s => s.id === draft.canaryServiceId))
const validSplit = computed(() => !!target.value && !!canary.value && Number.isInteger(draft.canaryPercent)
  && Number(draft.canaryPercent) >= 1 && Number(draft.canaryPercent) <= 100)
const options = {
  proxy: { name:'反向代理', icon:ArrowRightLeft }, static: { name:'静态文件', icon:Files },
  redirect: { name:'重定向', icon:CornerUpRight }, ai: { name:'AI 网关', icon:BrainCircuit },
  aggregate: { name:'JSON 聚合', icon:GitMerge },
}
const targets = computed(() => config.value.aiTargets?.filter(t => t.routeId === props.initial?.id) || [])
const aiPaths = computed(() => {
  const allowed = methods.value.toUpperCase().split(/[,，\s]+/).filter(Boolean)
  const paths: string[] = []
  if (!allowed.length || allowed.includes('GET')) paths.push('GET ' + aiApiPath(draft.pathPrefix, 'models'))
  if (!allowed.length || allowed.includes('POST')) {
    for (const task of new Set(targets.value.flatMap(tasks)))
      paths.push('POST ' + aiApiPath(draft.pathPrefix, operations[task]))
  }
  return paths
})
const aiPolicy = reactive({id:'ai-client', apiKeyEnv:''})
const aggregatePolicy = reactive({id:'aggregate-client', apiKeyEnv:''})
const newPolicy = computed(() => aggregating.value ? aggregatePolicy : aiPolicy)
const needsAuth = computed(() => aggregating.value || action.value === 'ai')
const needsPolicy = computed(() => needsAuth.value && !config.value.policies.some(p => p.apiKeyEnv || p.consumers?.length))
const policyIssue = computed(() => {
  if (!aggregating.value && !(action.value === 'redirect' && draft.redirectKeepQuery)) return ''
  for (const policy of config.value.policies) {
    if (!draft.policyIds.includes(policy.id)) continue
    const issue = routePolicyIssue(draft, policy)
    if (issue) return policy.id + ' · ' + issue
  }
  return ''
})
const upstream = computed(() => {
  if (action.value === 'static') return draft.mount ? 'sites/' + draft.mount : '待填写目录'
  if (action.value === 'redirect') return draft.redirect.split(/[?#]/, 1)[0] || '待填写地址'
  if (action.value === 'ai') return targets.value.length ? targets.value.length + ' 个模型部署' : '保存后添加模型部署'
  if (aggregating.value) return (draft.aggregate?.sources.length ?? 0) + ' 个源 · ' + (draft.aggregate?.timeoutMs ?? 1000) + ' 毫秒'
  return target.value?.id || '待选择服务'
})

function selectAction(key: string) {
  draft.action = key
  if (key === 'aggregate') draft.aggregate ??= blankAggregate()
  error.value = ''
}
function removeAggregate() {
  draft.aggregate = undefined
  selectAction(action.value)
}
function resetMatch() {
  methods.value = 'GET'
  headers.value = ''
  query.value = ''
  error.value = ''
}

function build(): Route {
  const issue = checkId(draft.id, config.value.routes, props.initial?.id) || noteIssue.value
  if (issue) throw new Error(issue)
  if (!protocol.value) throw new Error('请先创建监听器。')
  if (detached.value) throw new Error('请切回 JSON 聚合，或移除聚合设置。')
  if (incompatibleMatch.value) throw new Error('请清除冲突的匹配条件。')
  if (policyIssue.value) throw new Error(policyIssue.value)
  // Rebuild instead of saving hidden fields after a protocol or action change.
  const route = { ...blank(), host:'', id: draft.id, note: note.value, listenerId: draft.listenerId, action: action.value }
  Object.assign(route, routeOptions(draft, http.value, rollout.value, config.value.services, consumers.value))
  if (http.value || tls.value) {
    if (hostIssue.value) throw new Error(hostIssue.value)
    route.host = draft.host.toLowerCase().replace(/\.$/, '')
    if (!validSite(route.host))
      throw new Error('请输入完整域名、*.example.com 或 *，不含协议和端口。')
  }
  if (http.value) {
    if (prefixIssue.value) throw new Error('匹配路径 · ' + prefixIssue.value)
    route.pathPrefix = draft.pathPrefix
    route.priority = draft.priority
    if (aggregating.value) {
      Object.assign(route, aggregateOptions(draft.aggregate, config.value.services))
    } else {
      route.methods = [...new Set(methods.value.toUpperCase().split(/[,，\s]+/).filter(Boolean))]
      if (route.methods.some(m => !/^[A-Z][A-Z0-9_-]*$/.test(m))) throw new Error('请用逗号分隔 HTTP 方法。')
      route.headers = readPairs(headers.value, 'header')
      route.query = readPairs(query.value, 'query')
      if (route.methods.length > 32 || route.methods.some(m => m.length > 32) ||
        Object.keys(route.headers).length > 32 || Object.keys(route.query).length > 32)
        throw new Error('方法、请求头与查询条件各限 32 个，方法名限 32 字符。')
    }
    route.policyIds = [...draft.policyIds]
  } else {
    route.pathPrefix = ''
    route.idleSeconds = draft.idleSeconds
  }
  if (route.action === 'proxy') {
    if (!target.value) throw new Error('请选择与监听协议匹配的上游服务。')
    route.serviceId = draft.serviceId
    if (http.value) {
      if (rewriteIssue.value) throw new Error('目标前缀 · ' + rewriteIssue.value)
      route.stripPrefix = mode.value === 'strip'
      route.rewritePrefix = mode.value === 'replace' ? rewrite.value : ''
    }
  } else if (route.action === 'static') {
    if (!draft.mount || /[\\:]/.test(draft.mount) || draft.mount.split('/').some(x => !x || x.startsWith('.')))
      throw new Error('请使用 sites 下的相对目录，例如 portal/dist。')
    route.mount = draft.mount
    route.spa = draft.spa
    route.stripPrefix = draft.stripPrefix
  } else if (route.action === 'redirect') {
    const issue = redirectIssue(draft.redirect, code.value, draft.redirectKeepQuery)
    if (issue) throw new Error(issue)
    route.redirectCode = code.value
    route.redirect = draft.redirect
  }
  return route
}

function submit() {
  try {
    const candidate = build()
    const policy = prepareRoutePolicy(config.value, candidate, needsPolicy.value ? newPolicy.value : undefined)
    if (policy) candidate.policyIds.push(policy.id)
    emit('save', candidate, policy)
  } catch (err) {
    error.value = err instanceof Error ? err.message : '请检查路由字段。'
  }
}
</script>

<template>
  <form class="net-form net-compose" @submit.prevent="submit" @change="error=''">
    <div class="net-main">
      <h3 class="net-subtitle"><Network :size="16"/>入口与匹配</h3>
      <div class="net-grid">
        <label>路由标识
          <input v-model.trim="draft.id" required :readonly="!!initial" maxlength="64" placeholder="orders-api">
        </label>
        <label>监听器
          <select v-model="draft.listenerId" required>
            <option v-if="!config.listeners.length" value="" disabled>暂无监听器</option>
            <option v-for="l in config.listeners" :key="l.id" :value="l.id">
              {{ l.id }} · {{ l.protocol.toUpperCase() }} {{ address(l.bind, l.port) }}
            </option>
          </select>
        </label>
      </div>
      <label>
        <span class="note-label">备注 <small>{{ Array.from(note).length }} / 512</small></span>
        <input v-model="note" placeholder="可选，记录用途、环境或负责人" :aria-invalid="!!noteIssue">
      </label>
      <p v-if="noteIssue" class="net-error">{{ noteIssue }}</p>
      <p v-if="!protocol" class="net-note">请先在网络管理中创建监听器。</p>
      <template v-else>
        <div v-if="http || tls" :class="{ 'net-grid': http }">
          <label>{{ tls ? 'SNI 域名' : '域名' }}
            <input v-model.trim="draft.host" placeholder="api.example.com" required maxlength="253" :aria-invalid="!!draft.host && !!hostIssue">
          </label>
          <div v-if="http" class="path-field">
            <span v-if="aggregating">精确路径 · GET</span>
            <div v-else-if="action !== 'ai'" role="group" aria-label="路径匹配方式" class="match-options">
              <button type="button" :aria-pressed="!exact" @click="draft.exactPath=false">路径前缀</button>
              <button type="button" :aria-pressed="exact" @click="draft.exactPath=true">精确路径</button>
            </div>
            <span v-else>路径前缀</span>
            <input v-model.trim="draft.pathPrefix" :aria-label="exact ? '精确路径' : '路径前缀'" required placeholder="/api">
          </div>
        </div>
        <p v-if="aggregating" class="net-note">只接受精确域名或 IP。GET 请求须使用精确路径，不能带查询串或正文。</p>
        <p v-else-if="http || tls" class="net-note">
          *.example.com 匹配一级子域名，* 接收任意域名。
          {{ tls ? 'TLS 透传由后端终止加密。' : exact ? '精确路径 /api 仅匹配 /api，查询参数可另设条件。' : '前缀 /api 匹配 /api 和 /api/orders，不匹配 /apix。' }}
        </p>
        <p v-if="draft.host && hostIssue" class="net-error">{{ hostIssue }}</p>
        <p v-if="http && prefixIssue" class="net-error">{{ prefixIssue }}</p>
        <template v-if="http">
          <details :open="advanced" @toggle="advanced = ($event.target as HTMLDetailsElement).open">
            <summary><SlidersHorizontal :size="15"/>{{ aggregating ? '请求方法与优先级' : '高级匹配条件与优先级' }}<ChevronDown :size="15"/></summary>
            <div class="net-grid conditions">
              <label>请求方法
                <input v-if="aggregating" value="GET" readonly>
                <input v-else v-model="methods" placeholder="GET, POST · 留空不限">
              </label>
              <label>优先级
                <input v-model.number="draft.priority" type="number" min="-2147483648" max="2147483647" required>
              </label>
              <label v-if="!aggregating">请求头 · 每行一项
                <textarea v-model="headers" rows="3" placeholder="X-Region: cn" spellcheck="false"></textarea>
              </label>
              <label v-if="!aggregating">查询参数 · 每行一项
                <textarea v-model="query" rows="3" placeholder="version=2" spellcheck="false"></textarea>
              </label>
            </div>
          </details>
          <div class="trace">
            <label class="net-check"><input v-model="draft.requestId" type="checkbox" aria-describedby="trace-hint">生成请求 ID</label>
            <p v-if="aggregating" id="trace-hint" class="net-note">X-Request-ID 用于聚合响应和访问日志，不发给各源。</p>
            <p v-else id="trace-hint" class="net-note">网关生成 X-Request-ID，写入回源请求、响应和访问日志，便于排查同一次请求。</p>
          </div>
          <h3 class="net-subtitle"><GitFork :size="16"/>流量去向</h3>
          <div class="choice" role="group" aria-label="路由动作">
            <button v-for="(item, key) in options" :key="key" type="button"
              :aria-pressed="key === draft.action" @click="selectAction(key)">
              <component :is="item.icon" :size="15" aria-hidden="true"/>{{ item.name }}
            </button>
          </div>
        </template>
        <div v-if="draft.affinity && (!http || action !== 'proxy')" class="net-error incompatible" role="alert">
          <span>{{ groupingIssue }}切回原设置，或移除分组后再保存。</span>
          <button type="button" class="btn" @click="draft.affinity = undefined; error = ''">移除分组设置</button>
        </div>
        <div v-if="detached" class="net-error incompatible" role="alert">
          <span>当前动作不支持聚合。请切回原设置，或移除聚合设置后再保存。</span>
          <button type="button" class="btn" @click="removeAggregate">移除聚合设置</button>
        </div>
        <div v-if="incompatibleMatch" class="net-error incompatible" role="alert">
          <span>聚合只匹配 GET。请移除原请求头、查询条件及其他方法，或切回原动作。</span>
          <button type="button" class="btn" @click="resetMatch">清除冲突条件</button>
        </div>
        <template v-if="action === 'proxy'">
          <label>上游服务
            <select v-model="draft.serviceId" required>
              <option value="" disabled>{{ services.length ? '选择服务' : '暂无兼容服务' }}</option>
              <option v-for="s in services" :key="s.id" :value="s.id">
                {{ s.id }}{{ s.note ? ' · ' + s.note : '' }} · {{ s.protocol.toUpperCase() }} · {{ s.endpoints.length }} 个节点
              </option>
            </select>
          </label>
          <p v-if="!services.length" class="net-note">请先创建 {{ http ? 'HTTP、HTTPS 或 H2C' : tls ? 'TCP' : protocol.toUpperCase() }} 服务。</p>
          <p v-else-if="draft.serviceId && !target" class="net-error">原服务与当前入口不兼容，请重新选择。</p>
          <template v-if="http">
            <section class="rollout" :class="{ enabled:rollout || draft.affinity }">
              <label class="net-check">
                <input type="checkbox" v-model="rollout">启用灰度分流
              </label>
              <template v-if="rollout">
                <p v-if="services.length < 2" class="net-note">需要两个 HTTP、HTTPS 或 H2C 服务。请先添加另一个上游服务。</p>
                <div class="net-grid rollout-fields">
                  <label>灰度服务
                    <select v-model="draft.canaryServiceId" required>
                      <option value="" disabled>选择灰度服务</option>
                      <option v-for="s in candidates" :key="s.id" :value="s.id">{{ s.id }}{{ s.note ? ' · ' + s.note : '' }} · {{ s.protocol.toUpperCase() }}</option>
                    </select>
                  </label>
                  <label>灰度比例（%）
                    <input v-model.number="draft.canaryPercent" type="number" min="1" max="100" step="1" required>
                  </label>
                </div>
                <p v-if="draft.canaryServiceId && !canary" class="net-error">灰度服务已失效或与主服务相同，请重新选择。</p>
                <p v-if="draft.canaryPercent === 100" class="rollout-all">全部请求将发往灰度服务。关闭分流并发布可切回主服务。</p>
                <p class="net-note">重试留在原服务。所有请求都需通过主服务 IP 规则，灰度请求还需通过灰度服务的规则，拒绝时不会回退。</p>
              </template>
              <RouteAffinity v-model="draft.affinity" :rollout="rollout" :issue="groupingIssue"/>
            </section>
            <div class="net-grid">
              <label>回源路径
                <select v-model="mode">
                  <option value="keep">保留原路径</option>
                  <option value="strip">去掉匹配前缀</option>
                  <option value="replace">替换匹配前缀</option>
                </select>
              </label>
              <label v-if="mode === 'replace'">目标前缀
                <input v-model.trim="rewrite" required placeholder="/v2" :aria-invalid="!!rewriteIssue">
              </label>
            </div>
            <p v-if="rewriteIssue" class="net-error">{{ rewriteIssue }}</p>
          </template>
          <p v-else-if="tls" class="net-note">按客户端首次握手中的 SNI 选择后端。SSH、普通数据库连接请使用 TCP 监听。</p>
          <p v-else-if="protocol === 'tcp'" class="net-note">适合转发 SSH、数据库、缓存等 TCP 服务。按端口匹配，复用服务的节点与 IP 访问规则。</p>
          <p v-else class="net-note">适合 DNS 等数据报服务，按会话转发。SSH、常见数据库连接请使用 TCP 监听。</p>
          <label v-if="!http">空闲超时（秒）· 0 使用默认值
            <input v-model.number="draft.idleSeconds" type="number" min="0" max="31536000" required>
          </label>
        </template>
        <template v-else-if="action === 'static'">
          <label>静态目录 · 相对于 sites
            <input v-model.trim="draft.mount" placeholder="portal/dist" required>
          </label>
          <label class="net-check"><input v-model="draft.spa" type="checkbox">HTML 导航未命中时回退到 index.html</label>
          <label class="net-check"><input v-model="draft.stripPrefix" type="checkbox">查找文件时去掉匹配的路径前缀</label>
        </template>
        <template v-else-if="aggregating">
          <AggregateForm v-if="draft.aggregate" v-model="draft.aggregate" :services="services"/>
        </template>
        <template v-else-if="action === 'ai'">
          <p class="net-note">通过 OpenAI 兼容接口接入模型。绑定业务调用方或单密钥策略，并在「AI 网关」中配置至少一个模型部署后统一发布。</p>
        </template>
        <template v-else>
          <div class="net-grid redirect-fields">
            <label>重定向地址
              <input v-model.trim="draft.redirect" required placeholder="/docs/ 或 https://example.com/docs"
                spellcheck="false" :aria-invalid="!!redirectError" aria-describedby="redirect-hint">
            </label>
            <label>重定向状态码
              <select v-model.number="code">
                <option v-for="[status, text] in redirectOptions" :key="status" :value="status">{{ text }}</option>
              </select>
            </label>
          </div>
          <div class="query-mode" :class="{ active:draft.redirectKeepQuery && !redirectError }">
            <label class="net-check">
              <input type="checkbox" v-model="draft.redirectKeepQuery" aria-describedby="redirect-hint"
                :disabled="!draft.redirectKeepQuery && !keepAllowed">保留原查询参数
            </label>
            <p id="redirect-hint" :class="redirectError ? 'net-error' : 'net-note'" aria-live="polite">
              {{ redirectError || (draft.redirectKeepQuery
                ? '原样追加非空查询串。绑定的策略不能改写响应头 Location。'
                : '默认跳转到固定目标。只有不含 ? 或 # 的站内路径可以保留参数。') }}
            </p>
          </div>
          <p v-if="code === 301 || code === 308" class="net-note">永久跳转可能被浏览器长期缓存，正式切换前可用临时状态码验证。</p>
        </template>
        <template v-if="needsPolicy">
          <h3 class="net-subtitle"><KeyRound :size="16"/>同步创建调用方密钥策略</h3>
          <div class="net-grid">
            <label>策略标识<input v-model.trim="newPolicy.id" required maxlength="64" spellcheck="false"></label>
            <label>调用密钥环境变量名
              <input v-model.trim="newPolicy.apiKeyEnv" required maxlength="128" :placeholder="aggregating ? 'GATEPINE_KEY_SHOP' : 'GATEPINE_KEY_CHAT'" autocomplete="off" spellcheck="false">
            </label>
          </div>
          <p v-if="aggregating" class="net-note">仅填写网关进程读取的变量名。调用方通过 X-API-Key 提交密钥，网关不会把密钥发给聚合源。</p>
          <p v-else class="net-note">仅填写网关进程读取的变量名。调用方通过 Bearer 或 X-API-Key 提交密钥，供应商凭据另在模型部署中配置。</p>
        </template>
        <template v-if="http && config.policies.length">
          <h3 class="net-subtitle"><ShieldCheck :size="16"/>绑定策略</h3>
          <p v-if="needsAuth && !needsPolicy" class="net-note">请选择带密钥图标的策略。业务调用方与单密钥策略不能混用。</p>
          <p v-if="action === 'proxy' && draft.affinity?.source === 'consumer'" class="net-note">
            按调用方保持节点需要绑定一项标有调用方数量的策略。
          </p>
          <div class="policies">
            <label v-for="p in config.policies" :key="p.id" class="net-check" :title="p.consumers?.length ? '按业务调用方鉴权' : p.apiKeyEnv">
              <input v-model="draft.policyIds" :value="p.id" type="checkbox">{{ p.id }}{{ p.note ? ' · ' + p.note : '' }}
              <KeyRound v-if="p.apiKeyEnv || p.consumers?.length" :size="14" aria-hidden="true"/>
              <small v-if="p.consumers?.length">{{ p.consumers.length }} 个调用方</small>
            </label>
          </div>
          <p v-if="policyIssue" class="net-error">{{ policyIssue }}</p>
        </template>
      </template>
    </div>
    <aside class="net-rail">
      <h3><RouteIcon :size="16"/>路由预览</h3>
      <ol class="route-map">
        <li>
          <span>监听入口</span>
          <b>{{ listener?.id || '待创建监听器' }}</b>
          <code v-if="listener">{{ listener.protocol.toUpperCase() }} · {{ address(listener.bind, listener.port) }}</code>
          <small v-if="listener?.trustedProxies?.length">可信代理 {{ listener.trustedProxies.length }} 项</small>
        </li>
        <li>
          <span>{{ http ? '域名与路径' : tls ? 'SNI 域名' : '匹配方式' }}</span>
          <b>{{ http || tls ? (draft.host || '待填写域名') + (http ? draft.pathPrefix : '') : '按端口' }}</b>
          <small v-if="http">{{ exact ? '精确路径' : '路径前缀' }} · {{ aggregating ? 'GET' : methods.trim().toUpperCase() || '所有方法' }} · 优先级 {{ draft.priority }}</small>
          <small v-if="http && draft.requestId">关联 X-Request-ID</small>
        </li>
        <li>
          <span>{{ options[action as keyof typeof options]?.name }}</span>
          <TrafficSplit v-if="action === 'proxy' && http && rollout && validSplit" :primary="draft.serviceId"
            :canary="draft.canaryServiceId!" :percent="draft.canaryPercent!" />
          <b v-else>{{ upstream }}</b>
          <template v-if="action==='proxy' && target && !(http && rollout && validSplit)">
            <code v-for="(e,i) in target.endpoints.slice(0, 3)" :key="i">{{ address(e.host,e.port) }}</code>
            <small v-if="target.endpoints.length > 3">共 {{ target.endpoints.length }} 个节点</small>
          </template>
          <template v-else-if="action==='redirect'">
            <small>{{ redirectOptions.get(code) }}</small>
            <small :class="{ grouping:draft.redirectKeepQuery && !redirectError }">
              {{ redirectError ? '请检查跳转地址' : draft.redirectKeepQuery ? '保留原查询参数' : '固定目标' }}
            </small>
          </template>
          <small v-else-if="action==='static'">{{ draft.spa ? 'SPA 首页回退' : '未命中返回 404' }}</small>
          <small v-if="draft.affinity && !groupingIssue" class="grouping">{{ affinityLabel(draft.affinity, rollout) }}</small>
        </li>
      </ol>
      <template v-if="aggregating && draft.aggregate">
        <div class="rewrite-sample">
          <span>响应字段与读取路径</span>
          <code v-for="(s,i) in draft.aggregate.sources" :key="i">
            {{ s.name || '源 ' + (i+1) }} · {{ s.required === false ? '可选' : '必需' }}<br>
            {{ s.serviceId || '待选择服务' }}{{ s.path }}
          </code>
        </div>
        <p class="net-note">所有源均需通过服务 IP 访问控制，包括可选源。网关只向各源发送固定路径的 GET，不转发调用方凭据。</p>
      </template>
      <template v-if="http && action === 'proxy'">
        <div v-if="!prefixIssue && !rewriteIssue" class="rewrite-sample">
          <span>路径示例 · 保留查询参数</span>
          <code>{{ exampleRewrite(draft.pathPrefix, mode, rewrite, exact) }}</code>
        </div>
        <p class="net-note">gRPC 需使用 HTTP/2。明文回源选 H2C，加密回源选支持 HTTP/2 的 HTTPS 服务。</p>
      </template>
      <template v-if="action === 'ai' && !prefixIssue">
        <div v-if="aiPaths.length" class="rewrite-sample">
          <span>接口路径预览</span>
          <code v-for="path in aiPaths" :key="path">{{ path }}</code>
        </div>
        <p class="net-note">{{ targets.length ? '接口按部署任务与请求方法展示。' : '在 AI 网关添加模型部署后，可按任务查看调用路径。' }}</p>
      </template>
    </aside>
    <div class="net-foot">
      <div v-if="error" class="net-error" role="alert">{{ error }}</div>
      <button type="button" class="btn" @click="emit('cancel')">取消</button>
      <button type="submit" class="btn primary" :disabled="!protocol || !!groupingIssue || !!redirectError || !!policyIssue || detached || incompatibleMatch || (action === 'proxy' && !services.length)">保存到草案</button>
    </div>
  </form>
</template>

<style scoped>
.path-field{display:grid;min-width:0;gap:6px;font-size:13px;font-weight:560}
.match-options{display:flex;gap:2px;align-self:start;width:fit-content;padding:3px;margin-block:-5px;background:var(--net-tone);border-radius:7px}
.match-options button{font-weight:550;font-size:12px;padding:2px 9px;color:var(--net-muted);border-radius:5px;line-height:1.6}
.match-options button[aria-pressed=true]{background:white;color:var(--net-accent);box-shadow:0 1px 3px #17419922}
.rollout{display:grid;gap:12px;border-radius:10px;border:1px solid var(--net-stroke);padding:12px 14px}
.rollout.enabled{background:var(--hover,#f6f9ff);border-color:#d8e5ff}
.query-mode{padding:11px 14px;border:1px solid var(--net-stroke);border-radius:10px}
.query-mode.active{background:var(--hover,#f6f9ff);border-color:#d8e5ff;color:var(--net-accent)}
.query-mode p{margin:4px 0 0 22px;font-size:12px}
.query-mode label:has(:disabled){color:var(--net-muted);cursor:default}
@media(min-width:700px){.redirect-fields{grid-template-columns:minmax(0,1fr) minmax(0,190px)}}
.rollout-all{font-size:13px;color:#91530e}
.incompatible{display:flex;gap:8px;align-items:center;justify-content:space-between;flex-wrap:wrap}
.route-map li .grouping{color:var(--net-accent);font-weight:560}
@media(min-width:561px){.rollout-fields{grid-template-columns:minmax(0,1fr) 122px}}
@media(max-width:560px){.match-options button{min-height:32px}.match-options{margin-block:0}}
.note-label{display:flex;align-items:center;justify-content:space-between}
.note-label small,.rewrite-sample span{font-size:12px;font-weight:400;color:var(--net-muted)}
.rewrite-sample{display:grid;gap:6px;background:white;border:1px solid var(--net-stroke);border-radius:9px;padding:10px 14px}
.rewrite-sample code{color:var(--navy,#153a84);font:12px/1.65 ui-monospace,monospace;white-space:normal;overflow-wrap:anywhere}
details{border:1px solid var(--net-stroke);border-radius:9px;background:var(--hover,#f6f9ff);padding:11px 14px}
summary{display:flex;align-items:center;gap:8px;cursor:pointer;font-weight:550;font-size:13px;color:var(--navy,#153a84)}
summary::-webkit-details-marker{display:none}
summary svg:last-child{margin-left:auto}
details[open] summary svg:last-child{transform:rotate(180deg)}
.net-foot .net-error{margin-right:auto;flex:1 1 250px}
.route-map{display:grid;list-style:none;padding:0;margin:0}
.route-map li{position:relative;display:grid;gap:3px;padding:0 0 20px 24px}
.route-map li:last-child{padding-bottom:0}
.route-map li::before,.route-map li:not(:last-child)::after{content:'';position:absolute}
.route-map li::before{top:4px;left:2px;width:10px;height:10px;border-radius:50%;background:white;border:2px solid var(--blue);box-shadow:0 0 0 3px #e3edff}
.route-map li:not(:last-child)::after{left:6px;top:19px;bottom:1px;border-left:1px dashed #b9cdea}
.route-map span,.route-map small,.route-map code{font-size:12px;color:var(--net-muted)}
.route-map b{font-size:14px;font-weight:600}
.conditions{margin-top:12px}
.trace .net-note{font-size:12px;margin:4px 0 0 22px}
textarea{font:13px/1.6 ui-monospace,monospace;resize:vertical}
.choice{display:flex;gap:4px;background:var(--soft,#edf3ff);padding:4px;border-radius:10px}
.choice button{flex:1;white-space:nowrap;cursor:pointer;background:transparent;border:0;border-radius:7px;padding:8px 0;color:var(--net-muted);font:inherit;font-size:13px}
.choice button[aria-pressed=true]{background:white;color:var(--blue, #2359ce);box-shadow:0 1px 4px #153a8420;font-weight:600}
.policies{display:flex;align-items:center;flex-wrap:wrap;gap:8px 12px;font-size:13px;max-height:180px;overflow:auto}
.policies .net-check{padding:7px 9px;border-radius:8px;background:var(--hover)}
.policies svg,.policies .net-check:has(:checked){color:var(--blue)}
.policies .net-check:has(:checked){background:var(--net-tone)}
@media(max-width:560px){
  .choice{display:grid;grid-template-columns:repeat(2,minmax(0,1fr))}
  .choice button:last-child{grid-column:1/-1}
  .net-foot .net-error{flex-basis:100%}
}
</style>
