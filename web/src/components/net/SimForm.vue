<script setup lang="ts">
import { computed, nextTick, reactive, ref, watch } from 'vue'
import type { Context, Route } from '../../types'
import { address, aiApiPath, validAddress } from './resources'
import { readPairs, writePairs } from './pairs'
import TrafficSplit from './TrafficSplit.vue'
import { tasks, operations } from '../ai/targets'
import { actions, type Sample, type Simulation } from '../simulation/samples'
import ComparePanel from '../simulation/ComparePanel.vue'
import Decision from '../simulation/Decision.vue'

const props = defineProps<{ ctx: Context, initial?: Route }>()
const emit = defineEmits<{ cancel: [] }>()
const config = computed(() => props.ctx.config)
const initial = props.initial || config.value.routes[0]
const deployment = initial?.action === 'ai' && config.value.aiTargets?.find(t => t.routeId === initial.id)
const aiOperation = deployment && initial.methods.includes('POST') ? operations[tasks(deployment)[0]] : 'models'
const input = reactive({
  peerIp: '',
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
const comparison = ref<InstanceType<typeof ComparePanel>>()
const entry = ref<HTMLSelectElement>()
const answer = ref<HTMLElement>()
const error = ref('')
const busy = ref(false)

const locked = computed(()=>busy.value || comparison.value?.busy)
let generation = 0
function invalidate() {
  generation++
  result.value = undefined
  error.value = ''
}
watch(input,invalidate)
watch(config,()=>{ invalidate(); comparison.value?.reset() },{deep:true})

function example():Sample {
  if ((http.value || tls.value) && !input.host) throw new Error('请填写用于试算的域名。')
  if (http.value && !input.method) throw new Error('请填写用于试算的请求方法。')
  const sample:Sample = {
    listenerId:input.listenerId,
    host:http.value || tls.value ? input.host : '',
    method:http.value ? input.method.toUpperCase() : '',
    path:http.value ? input.path : '/',
    headers:http.value ? readPairs(input.headers,'header') : {},
    query:http.value ? readPairs(input.query,'query') : {},
  }
  if (input.peerIp) {
    if (!validAddress(input.peerIp)) throw new Error('请填写有效的直连 IP，不带端口或网段。')
    sample.peerIp = input.peerIp
  }
  if (!sample.path.startsWith('/') || /[\s#]/.test(sample.path))
    throw new Error('路径应以 / 开头，不含空格与片段。')
  const mark = sample.path.indexOf('?')
  if (mark !== -1) {
    const params = new URLSearchParams(sample.path.slice(mark + 1))
    const entries = new Map(Object.entries(sample.query))
    params.forEach((value,key) => {
      if (entries.has(key)) throw new Error('重复的查询参数 ' + key)
      entries.set(key,value)
    })
    sample.path = sample.path.slice(0,mark)
    sample.query = Object.fromEntries(entries)
  }
  return sample
}

function fill(sample:Sample) {
  const listener = config.value.listeners.find(l=>l.id===sample.listenerId)
  if (!listener || ['http','https'].includes(listener.protocol)!==!!sample.method ||
    (!sample.method && (listener.protocol==='tls')!==!!sample.host)) {
    error.value = '该监听器在当前草案中已移除或协议不符，仍可对照生效配置。'
    return
  }
  error.value = ''
  Object.assign(input, {
    ...sample, peerIp:sample.peerIp || '', headers:writePairs(sample.headers),
    query:Object.entries(sample.query).map(([key,val])=>key+'='+val).join('\n'),
  })
  entry.value?.focus()
  entry.value?.scrollIntoView({block:'center'})
}

function add() {
  if (locked.value) return
  error.value = ''
  try { comparison.value?.add(example()) }
  catch (err) { error.value = (err as Error).message }
}

async function simulate() {
  if (locked.value) return
  result.value = undefined
  error.value = ''
  busy.value = true
  const id = generation
  try {
    const value = await props.ctx.api<Simulation>('/simulate','POST',{config:config.value,...example()})
    if (id===generation) {
      result.value = value
      await nextTick()
      answer.value?.scrollIntoView({block:'nearest'})
    }
  } catch (err) {
    if (id===generation) error.value = err instanceof Error ? err.message : '路由试算失败，请检查配置。'
  } finally { busy.value = false }
}
</script>

<template>
  <form class="net-form" autocomplete="off" @submit.prevent="simulate">
    <p class="net-note">按当前草案匹配，不连接上游、不发送业务请求。请使用测试值，避免填写实际令牌。</p>
    <label>监听器
      <select ref="entry" v-model="input.listenerId" :disabled="locked" required>
        <option v-if="!config.listeners.length" value="" disabled>请先创建监听器</option>
        <option v-for="l in config.listeners" :key="l.id" :value="l.id">
          {{ l.id }} · {{ l.protocol.toUpperCase() }} {{ address(l.bind, l.port) }}
        </option>
      </select>
    </label>
    <div :class="{'net-grid':http || tls}">
      <label v-if="http || tls">{{ tls ? 'SNI 域名' : '请求域名' }}
        <input v-model.trim="input.host" :disabled="locked" required placeholder="api.example.com">
      </label>
      <label>直接连接 IP（选填）
        <input v-model.trim="input.peerIp" :disabled="locked" placeholder="192.0.2.10" spellcheck="false">
      </label>
    </div>
    <template v-if="http">
      <div class="net-grid">
        <label>请求方法
          <input v-model.trim="input.method" :disabled="locked" required placeholder="GET">
        </label>
        <label>路径
          <input v-model.trim="input.path" :disabled="locked" required placeholder="/api/orders">
        </label>
      </div>
      <div class="net-grid">
        <label>请求头 · 每行一项
          <textarea v-model="input.headers" :disabled="locked" placeholder="X-Region: cn" rows="2" spellcheck="false"></textarea>
        </label>
        <label>查询参数 · 每行一项
          <textarea v-model="input.query" :disabled="locked" placeholder="version=2" rows="2" spellcheck="false"></textarea>
        </label>
      </div>
    </template>
    <section v-if="result" ref="answer" class="sim-result" aria-live="polite">
      <strong>{{ result.routeId ? '匹配路由 ' + result.routeId : '未匹配到路由' }}</strong>
      <dl v-if="result.routeId">
        <template v-if="rule?.note"><dt>路由备注</dt><dd>{{ rule.note }}</dd></template>
        <dt>动作</dt><dd>{{ actions[result.action] || result.action }}</dd>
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
      <Decision :result="result" class="decision-detail"/>
      <ol v-if="result.reasons?.length">
        <li v-for="(reason, i) in result.reasons" :key="i">{{ reason }}</li>
      </ol>
    </section>
    <ComparePanel ref="comparison" :ctx="ctx" :disabled="busy" @fill="fill"/>
    <div v-if="error" role="alert" class="net-error">{{ error }}</div>
    <div class="net-foot">
      <button type="button" class="btn" @click="emit('cancel')">关闭</button>
      <button type="button" class="btn" :disabled="locked || !protocol" @click="add">加入样例</button>
      <button type="submit" class="btn primary" :disabled="locked || !protocol">{{ busy ? '试算中…' : '开始试算' }}</button>
    </div>
  </form>
</template>

<style scoped>
.decision-detail{margin-top:10px;padding-top:10px;border-top:1px solid #d6e3fb}
textarea{font:13px/1.6 ui-monospace,monospace;resize:vertical}
.sim-result{scroll-margin-block:80px;background:var(--soft,#edf3ff);border-radius:12px;padding:16px;font-size:13px;line-height:1.7;overflow-wrap:anywhere}
.sim-result strong{font-size:14px;color:var(--navy,#153a84)}
.sim-result dl{display:grid;grid-template-columns:74px minmax(0,1fr);row-gap:6px;margin:10px 0 0}
.sim-result dt{opacity:.76}
.sim-result dd{margin:0;font-family:ui-monospace,monospace}
.sim-result ol{padding-left:18px;margin:10px 0 0}
</style>
