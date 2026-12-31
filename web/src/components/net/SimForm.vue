<script setup lang="ts">
import { computed, reactive, ref, watch } from 'vue'
import type { Context, Route } from '../../types'
import { address, aiApiPath } from './resources'
import { readPairs, writePairs } from './pairs'
import TrafficSplit from './TrafficSplit.vue'
import { tasks, operations } from '../ai/targets'

interface Simulation {
  routeId: string
  action: string
  redirectCode?: number
  canaryServiceId?: string
  canaryPercent?: number
  target: string
  path: string
  reasons: string[]
}

const props = defineProps<{ ctx: Context, initial?: Route }>()
const emit = defineEmits<{ cancel: [] }>()
const config = computed(() => props.ctx.config)
const initial = props.initial || config.value.routes[0]
const deployment = initial?.action === 'ai' && config.value.aiTargets?.find(t => t.routeId === initial.id)
const aiOperation = deployment && initial.methods.includes('POST') ? operations[tasks(deployment)[0]] : 'models'
const input = reactive({
  listenerId: initial?.listenerId || config.value.listeners[0]?.id || '',
  host: initial?.host.replace(/^\*\./, 'demo.').replace(/^\*$/, 'demo.example.com') || '',
  method: initial?.action === 'ai' ? (initial.methods.includes('POST') ? 'POST' : 'GET') : initial?.methods[0] || 'GET',
  path: initial?.action === 'ai' ? aiApiPath(initial.pathPrefix, aiOperation) : initial?.pathPrefix || '/',
  headers: writePairs(initial?.headers || {}),
  query: Object.entries(initial?.query || {}).map(([key, value]) => key + '=' + value).join('\n')
})
const protocol = computed(() => config.value.listeners.find(l => l.id === input.listenerId)?.protocol)
const http = computed(() => ['http', 'https'].includes(protocol.value || ''))
const tls = computed(() => protocol.value === 'tls')
const result = ref<Simulation>()
const rule = computed(() => config.value.routes.find(r => r.id === result.value?.routeId))
const service = computed(() => config.value.services.find(s => s.id === rule.value?.serviceId))
const canary = computed(() => config.value.services.find(s => s.id === result.value?.canaryServiceId))
const actionName: Record<string,string> = {proxy:'反向代理', static:'静态文件', redirect:'重定向', ai:'AI 网关'}
const error = ref('')
const busy = ref(false)

watch(input, () => {
  result.value = undefined
  error.value = ''
})

async function simulate() {
  if (busy.value) return
  result.value = undefined
  error.value = ''
  busy.value = true
  try {
    const payload = {
      config: config.value,
      listenerId: input.listenerId,
      host: http.value || tls.value ? input.host : '',
      method: http.value ? input.method.toUpperCase() : '',
      path: http.value ? input.path : '/',
      headers: http.value ? readPairs(input.headers, 'header') : {},
      query: http.value ? readPairs(input.query, 'query') : {}
    }
    if (!payload.path.startsWith('/') || /[\s#]/.test(payload.path))
      throw new Error('路径应以 / 开头，不含空格与片段。')
    const mark = payload.path.indexOf('?')
    if (mark !== -1) {
      const params = new URLSearchParams(payload.path.slice(mark + 1))
      const entries = new Map(Object.entries(payload.query))
      params.forEach((value, key) => {
        if (entries.has(key)) throw new Error('重复的查询参数 ' + key)
        entries.set(key, value)
      })
      payload.path = payload.path.slice(0, mark)
      payload.query = Object.fromEntries(entries)
    }
    result.value = await props.ctx.api<Simulation>('/simulate', 'POST', payload)
  } catch (err) {
    error.value = err instanceof Error ? err.message : '路由试算失败，请检查配置。'
  } finally {
    busy.value = false
  }
}
</script>

<template>
  <form class="net-form" @submit.prevent="simulate">
    <p class="net-note">按当前草案匹配，不连接上游、不发送业务请求。请使用测试值，避免填写实际令牌。</p>
    <label>监听器
      <select v-model="input.listenerId" :disabled="busy" required>
        <option v-if="!config.listeners.length" value="" disabled>请先创建监听器</option>
        <option v-for="l in config.listeners" :key="l.id" :value="l.id">
          {{ l.id }} · {{ l.protocol.toUpperCase() }} {{ address(l.bind, l.port) }}
        </option>
      </select>
    </label>
    <label v-if="http || tls">{{ tls ? 'SNI 域名' : '请求域名' }}
      <input v-model.trim="input.host" :disabled="busy" required placeholder="api.example.com">
    </label>
    <template v-if="http">
      <div class="net-grid">
        <label>请求方法
          <input v-model.trim="input.method" :disabled="busy" required placeholder="GET">
        </label>
        <label>路径
          <input v-model.trim="input.path" :disabled="busy" required placeholder="/api/orders">
        </label>
      </div>
      <div class="net-grid">
        <label>请求头 · 每行一项
          <textarea v-model="input.headers" :disabled="busy" placeholder="X-Region: cn" rows="2" spellcheck="false"></textarea>
        </label>
        <label>查询参数 · 每行一项
          <textarea v-model="input.query" :disabled="busy" placeholder="version=2" rows="2" spellcheck="false"></textarea>
        </label>
      </div>
    </template>
    <section v-if="result" class="sim-result" aria-live="polite">
      <strong>{{ result.routeId ? '匹配路由 ' + result.routeId : '未匹配到路由' }}</strong>
      <dl v-if="result.routeId">
        <template v-if="rule?.note"><dt>路由备注</dt><dd>{{ rule.note }}</dd></template>
        <dt>动作</dt><dd>{{ actionName[result.action] || result.action }}</dd>
        <template v-if="result.action === 'redirect'"><dt>状态码</dt><dd>{{ result.redirectCode || rule?.redirectCode || 307 }}</dd></template>
        <template v-if="http && rule"><dt>匹配方式</dt><dd>{{ rule.exactPath ? '精确路径' : '路径前缀' }}</dd></template>
        <template v-if="result.canaryServiceId && result.canaryPercent">
          <dt>流量分配</dt>
          <dd><TrafficSplit :primary="result.target" :canary="result.canaryServiceId" :percent="result.canaryPercent"/></dd>
          <template v-if="canary?.note"><dt>灰度备注</dt><dd>{{ canary.note }}</dd></template>
        </template>
        <template v-else><dt>目标</dt><dd>{{ result.target }}</dd></template>
        <template v-if="service?.note"><dt>{{ canary ? '主服务备注' : '服务备注' }}</dt><dd>{{ service.note }}</dd></template>
        <template v-if="http && result.path && result.action !== 'redirect'"><dt>最终路径</dt><dd>{{ result.path }}</dd></template>
      </dl>
      <ol v-if="result.reasons?.length">
        <li v-for="(reason, i) in result.reasons" :key="i">{{ reason }}</li>
      </ol>
    </section>
    <div v-if="error" role="alert" class="net-error">{{ error }}</div>
    <div class="net-foot">
      <button type="button" class="btn" @click="emit('cancel')">关闭</button>
      <button type="submit" class="btn primary" :disabled="busy || !protocol">{{ busy ? '试算中…' : '开始试算' }}</button>
    </div>
  </form>
</template>

<style scoped>
textarea{font:13px/1.6 ui-monospace,monospace;resize:vertical}
.sim-result{background:var(--soft,#edf3ff);border-radius:12px;padding:16px;font-size:13px;line-height:1.7;overflow-wrap:anywhere}
.sim-result strong{font-size:14px;color:var(--navy,#153a84)}
.sim-result dl{display:grid;grid-template-columns:74px minmax(0,1fr);row-gap:6px;margin:10px 0 0}
.sim-result dt{opacity:.76}
.sim-result dd{margin:0;font-family:ui-monospace,monospace}
.sim-result ol{padding-left:18px;margin:10px 0 0}
</style>
