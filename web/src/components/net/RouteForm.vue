<script setup lang="ts">
import { computed, reactive, ref } from 'vue'
import type { Context, Route } from '../../types'
import { address, checkId, checkNote, validSite } from './resources'
import {
  checkPrefix, exampleRewrite, readPairs, redirectIssue, redirectOptions, writePairs, type PrefixMode
} from './pairs'

const props = defineProps<{ ctx: Context, initial?: Route, site?: Route }>()
const emit = defineEmits<{ save: [value: Route], cancel: [] }>()
const config = computed(() => props.ctx.config)
const blank = (): Route => ({
  id: '', listenerId: props.site?.listenerId || config.value.listeners[0]?.id || '', host: props.site?.host || '', pathPrefix: '/',
  methods: [], headers: {}, query: {}, priority: 0, action: 'proxy', serviceId: '',
  note: '', rewritePrefix: '', redirectCode: 0, stripPrefix: false, mount: '', spa: false, redirect: '', policyIds: [], idleSeconds: 0
})
const draft = reactive<Route>(props.initial ? JSON.parse(JSON.stringify(props.initial)) : blank())
const note = ref(draft.note || '')
const rewrite = ref(draft.rewritePrefix || '')
const mode = ref<PrefixMode>(rewrite.value ? 'replace' : draft.stripPrefix ? 'strip' : 'keep')
const code = ref(draft.redirectCode ?? 0)
const prefixIssue = computed(() => checkPrefix(draft.pathPrefix))
const rewriteIssue = computed(() => mode.value === 'replace' ? checkPrefix(rewrite.value) : '')
const noteIssue = computed(() => checkNote(note.value))
const methods = ref(draft.methods.join(', '))
const headers = ref(writePairs(draft.headers))
const query = ref(Object.entries(draft.query).map(([key, value]) => key + '=' + value).join('\n'))
const advanced = ref(Boolean(headers.value || query.value || methods.value || draft.priority))
const error = ref('')
const protocol = computed(() => config.value.listeners.find(l => l.id === draft.listenerId)?.protocol)
const http = computed(() => ['http', 'https'].includes(protocol.value || ''))
const tls = computed(() => protocol.value === 'tls')
const services = computed(() => config.value.services.filter(s => http.value
  ? ['http', 'https', 'h2c'].includes(s.protocol)
  : s.protocol === (tls.value ? 'tcp' : protocol.value)))
const target = computed(() => services.value.find(s => s.id === draft.serviceId))
const action = computed(() => http.value ? draft.action : 'proxy')
const options = { proxy: '反向代理', static: '静态文件', redirect: '重定向' }

function build(): Route {
  const issue = checkId(draft.id, config.value.routes, props.initial?.id) || noteIssue.value
  if (issue) throw new Error(issue)
  if (!protocol.value) throw new Error('请先创建监听器。')
  // Rebuild instead of saving hidden fields after a protocol or action change.
  const route = { ...blank(), id: draft.id, note: note.value, listenerId: draft.listenerId, action: action.value }
  if (http.value || tls.value) {
    route.host = draft.host.toLowerCase().replace(/\.$/, '')
    if (!validSite(route.host))
      throw new Error('请输入完整域名、*.example.com 或 *，不含协议和端口。')
  }
  if (http.value) {
    if (prefixIssue.value) throw new Error('匹配前缀 · ' + prefixIssue.value)
    route.pathPrefix = draft.pathPrefix
    route.priority = draft.priority
    route.methods = [...new Set(methods.value.toUpperCase().split(/[,，\s]+/).filter(Boolean))]
    if (route.methods.some(m => !/^[A-Z][A-Z0-9_-]*$/.test(m))) throw new Error('请用逗号分隔 HTTP 方法。')
    route.headers = readPairs(headers.value, 'header')
    route.query = readPairs(query.value, 'query')
    if (route.methods.length > 32 || route.methods.some(m => m.length > 32) ||
      Object.keys(route.headers).length > 32 || Object.keys(route.query).length > 32)
      throw new Error('方法、请求头与查询条件各限 32 个，方法名限 32 字符。')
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
  } else {
    const issue = redirectIssue(draft.redirect, code.value)
    if (issue) throw new Error(issue)
    route.redirectCode = code.value
    route.redirect = draft.redirect
  }
  return route
}

function submit() {
  try {
    emit('save', build())
  } catch (err) {
    error.value = err instanceof Error ? err.message : '请检查路由字段。'
  }
}
</script>

<template>
  <form class="net-form" @submit.prevent="submit">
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
          <input v-model.trim="draft.host" placeholder="api.example.com" required maxlength="253">
        </label>
        <label v-if="http">路径前缀
          <input v-model.trim="draft.pathPrefix" required placeholder="/api">
        </label>
      </div>
      <p v-if="http || tls" class="net-note">
        *.example.com 匹配一级子域名，* 接收任意域名。
        {{ tls ? 'TLS 透传由后端终止加密。' : '前缀 /api 匹配 /api 和 /api/orders，不匹配 /apix。' }}
      </p>
      <p v-if="http && prefixIssue" class="net-error">{{ prefixIssue }}</p>
      <template v-if="http">
        <details :open="advanced" @toggle="advanced = ($event.target as HTMLDetailsElement).open">
          <summary>高级匹配条件与优先级</summary>
          <div class="net-grid conditions">
            <label>请求方法
              <input v-model="methods" placeholder="GET, POST · 留空不限">
            </label>
            <label>优先级
              <input v-model.number="draft.priority" type="number" min="-2147483648" max="2147483647" required>
            </label>
            <label>请求头 · 每行一项
              <textarea v-model="headers" rows="3" placeholder="X-Region: cn" spellcheck="false"></textarea>
            </label>
            <label>查询参数 · 每行一项
              <textarea v-model="query" rows="3" placeholder="version=2" spellcheck="false"></textarea>
            </label>
          </div>
        </details>
        <div class="choice" role="group" aria-label="路由动作">
          <button v-for="(title, key) in options" :key="key" type="button"
            :aria-pressed="key === draft.action" @click="draft.action = key">{{ title }}</button>
        </div>
      </template>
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
        <p v-else-if="target" class="net-note">
          <span v-if="target.note" class="service-note">{{ target.note }}</span>
          {{ target.endpoints.slice(0, 3).map(e => address(e.host, e.port)).join(' · ') }}
          {{ target.endpoints.length > 3 ? '等 ' + target.endpoints.length + ' 个节点' : '' }}
        </p>
        <template v-if="http">
          <p class="net-note">gRPC 需使用 HTTP/2。明文回源选 H2C，加密回源选支持 HTTP/2 的 HTTPS 服务。</p>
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
          <div v-else-if="!prefixIssue" class="rewrite-sample">
            <span>路径示例 · 保留查询参数</span>
            <code>{{ exampleRewrite(draft.pathPrefix, mode, rewrite) }}</code>
          </div>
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
      <template v-else>
        <label>重定向地址
          <input v-model.trim="draft.redirect" required placeholder="https://example.com/docs 或 /docs">
        </label>
        <label>重定向状态码
          <select v-model.number="code">
            <option v-for="[status, text] in redirectOptions" :key="status" :value="status">{{ text }}</option>
          </select>
        </label>
        <p v-if="code === 301 || code === 308" class="net-note">永久跳转可能被浏览器长期缓存，正式切换前可用临时状态码验证。</p>
      </template>
      <div v-if="http && config.policies.length" class="policies">
        <b>绑定策略</b>
        <label v-for="p in config.policies" :key="p.id" class="net-check">
          <input v-model="draft.policyIds" :value="p.id" type="checkbox">{{ p.id }}
        </label>
      </div>
    </template>
    <div v-if="error" class="net-error" role="alert">{{ error }}</div>
    <div class="net-foot">
      <button type="button" class="btn" @click="emit('cancel')">取消</button>
      <button type="submit" class="btn primary" :disabled="!protocol || (action === 'proxy' && !services.length)">保存到草案</button>
    </div>
  </form>
</template>

<style scoped>
.note-label{display:flex;align-items:center;justify-content:space-between}
.note-label small,.rewrite-sample span{font-size:12px;font-weight:400;color:var(--net-muted)}
.service-note{display:block;color:var(--navy,#153a84);overflow-wrap:anywhere}
.rewrite-sample{display:grid;gap:6px;background:var(--hover,#f6f9ff);border:1px solid var(--net-stroke);border-radius:9px;padding:10px 14px}
.rewrite-sample code{color:var(--navy,#153a84);font:13px/1.5 ui-monospace,monospace;white-space:normal;overflow-wrap:anywhere}
details{border:1px solid var(--net-stroke);border-radius:9px;background:var(--hover,#f6f9ff);padding:11px 14px}
summary{cursor:pointer;font-weight:550;font-size:13px;color:var(--navy,#153a84)}
.conditions{margin-top:12px}
textarea{font:13px/1.6 ui-monospace,monospace;resize:vertical}
.choice{display:flex;gap:4px;background:var(--soft,#edf3ff);padding:4px;border-radius:10px}
.choice button{flex:1;cursor:pointer;background:transparent;border:0;border-radius:7px;padding:8px 0;color:var(--net-muted);font:inherit;font-size:13px}
.choice button[aria-pressed=true]{background:white;color:var(--blue, #2359ce);box-shadow:0 1px 4px #153a8420;font-weight:600}
.policies{display:flex;align-items:center;flex-wrap:wrap;gap:8px 15px;font-size:13px}
</style>
