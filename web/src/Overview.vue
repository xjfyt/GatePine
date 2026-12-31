<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import {
  Activity, ArrowDownLeft, ArrowRight, ArrowUpRight, Cable, ChartNoAxesColumn,
  ChevronRight, CircleAlert, Clock3, Download, FileBadge, Globe2, Layers3, LoaderCircle,
  MemoryStick, Network, Pause, Play, Route, Search, Server, Timer, X,
} from 'lucide-vue-next'
import Traffic from './Traffic.vue'
import type { Config, Context, GatewayMetrics, LogEntry } from './types'

const props = defineProps<{
  ctx: Context
  metrics: GatewayMetrics | null
  published: Config
  pending: boolean
  error: string
}>()
const emit = defineEmits<{ refresh: [] }>()

const integer = new Intl.NumberFormat('zh-CN')
const fraction = new Intl.NumberFormat('zh-CN', { maximumFractionDigits: 2 })
const timestamp = new Intl.DateTimeFormat('zh-CN', {
  month: '2-digit', day: '2-digit', hour: '2-digit', minute: '2-digit', second: '2-digit',
  fractionalSecondDigits: 3, hourCycle: 'h23',
})
const count = (value: number) => integer.format(value)
const displayTime = (time: string) => Number.isFinite(Date.parse(time)) ? timestamp.format(Date.parse(time)) : '—'
const delay = (ms: number) => ms > 0 && ms < .01 ? '< 0.01' : fraction.format(ms)
function bytes(n: number) {
  const units = ['B', 'KiB', 'MiB', 'GiB', 'TiB', 'PiB']
  let i = 0
  while (n >= 1024 && i < units.length - 1) { n /= 1024; i++ }
  return fraction.format(n) + ' ' + units[i]
}
function uptime(seconds: number) {
  if (seconds < 60) return seconds + ' 秒'
  if (seconds < 3600) return Math.floor(seconds / 60) + ' 分钟'
  if (seconds < 86400) return Math.floor(seconds / 3600) + ' 小时 ' + Math.floor(seconds / 60 % 60) + ' 分'
  return Math.floor(seconds / 86400) + ' 天 ' + Math.floor(seconds / 3600 % 24) + ' 小时'
}
const resources = computed(() => [
  { name: '监听器', icon: Network, page: 'listeners', total: props.published.listeners.length },
  { name: '服务', icon: Server, page: 'services', total: props.published.services.length },
  { name: '路由', icon: Route, page: 'routes', total: props.published.routes.length },
  { name: '证书', icon: FileBadge, page: 'certificates', total: props.published.certificates.length },
  { name: '策略', icon: Layers3, page: 'policies', total: props.published.policies.length },
])
const topRoutes = computed(() => props.metrics?.routes.slice(0, 5) ?? [])
const unhealthy = computed(() => props.metrics?.health.filter(endpoint => !endpoint.healthy) ?? [])
const health = computed(() => [
  ...unhealthy.value, ...(props.metrics?.health.filter(endpoint => endpoint.healthy) ?? []),
])
const query = ref('')
const status = ref('all')
const method = ref('')
const frozen = ref<LogEntry[] | null>(null)
const logs = computed(() => frozen.value ?? props.metrics?.logs ?? [])
const methods = computed(() => [...new Set([...logs.value.map(row => row.method), method.value].filter(Boolean))].sort())
const filtered = computed(() => {
  const term = query.value.trim().toLowerCase()
  return logs.value.filter(row => {
    if (status.value === 'error' && row.status < 400) return false
    if (status.value !== 'all' && status.value !== 'error' && Math.floor(row.status / 100) !== Number(status.value)) return false
    if (method.value && method.value !== row.method) return false
    return !term || [row.route, row.upstream, row.method, String(row.status)].some(field => field.toLowerCase().includes(term))
  })
})
function resetFilters() {
  query.value = ''
  status.value = 'all'
  method.value = ''
}
watch(() => props.ctx.page, () => { frozen.value = null; resetFilters() })
function download() {
  const blob = new Blob([JSON.stringify(filtered.value, null, 2)], { type:'application/json' })
  const link = document.createElement('a')
  link.href = URL.createObjectURL(blob)
  link.download = 'gatepine-access-' + new Date().toISOString().replace(/[:.]/g, '-') + '.json'
  link.click()
  setTimeout(() => URL.revokeObjectURL(link.href), 1000)
}
</script>

<template>
  <div class="overview">
    <div v-if="error" class="panel alert" role="alert">
      <CircleAlert :size="17" />
      <span>{{ metrics ? '刷新失败，当前仍显示上次采样。' : '无法获取运行指标。' }}{{ error }}</span>
      <button class="btn small" :disabled="pending" @click="emit('refresh')">重试</button>
    </div>
    <div v-if="!metrics && !error" class="panel blank" role="status"><LoaderCircle class="gp-spin" :size="18" />正在读取运行指标</div>
    <template v-if="metrics && ctx.page === 'logs'">
      <section class="panel log-panel">
        <header class="filters">
          <label class="lookup">
            <Search :size="16" aria-hidden="true" />
            <input v-model="query" type="search" aria-label="搜索访问日志" placeholder="搜索路由、上游地址或状态码">
          </label>
          <select v-model="method" aria-label="按请求方法筛选">
            <option value="">全部方法</option>
            <option v-for="item in methods" :key="item" :value="item">{{ item }}</option>
          </select>
          <select v-model="status" aria-label="按状态码筛选">
            <option value="all">全部状态</option>
            <option value="error">仅错误</option>
            <option v-for="item in [1,2,3,4,5]" :key="item" :value="String(item)">{{ item }}xx</option>
          </select>
          <div class="spacer" />
          <button class="btn" :aria-pressed="!!frozen" @click="frozen = frozen ? null : logs.slice()">
            <Play v-if="frozen" :size="14" /><Pause v-else :size="14" />{{ frozen ? '恢复刷新' : '暂停刷新' }}
          </button>
          <button class="btn" :disabled="!filtered.length" @click="download"><Download :size="15" />导出 JSON</button>
        </header>
        <div class="caption">
          <span>{{ frozen ? '已暂停列表刷新' : '最近 100 条访问记录' }} · 显示 {{ filtered.length }} / {{ logs.length }} 条</span>
          <button v-if="query || method || status !== 'all'" class="link" @click="resetFilters"><X :size="13"/>清除筛选</button>
        </div>
        <div class="table-wrap">
          <table aria-label="访问日志">
            <thead><tr><th>本地时间</th><th>方法</th><th>路由</th><th>状态码</th><th>耗时</th><th>上游地址</th></tr></thead>
            <tbody>
              <tr v-for="(row, index) in filtered" :key="row.time + '-' + index">
                <td :title="row.time" class="muted mono">{{ displayTime(row.time) }}</td>
                <td class="mono"><b>{{ row.method }}</b></td>
                <td class="clip" :title="row.route">{{ row.route }}</td>
                <td><span class="badge mono" :class="row.status >= 500 ? 'bad' : row.status >= 400 ? 'warn' : 'ok'">{{ row.status }}</span></td>
                <td>{{ delay(row.durationMs) }} ms</td>
                <td class="clip muted mono" :title="row.upstream">{{ row.upstream === '-' ? '—' : row.upstream }}</td>
              </tr>
            </tbody>
          </table>
        </div>
        <div v-if="!filtered.length" class="blank">
          <Search :size="21" />
          <span>{{ logs.length ? '没有符合筛选条件的访问记录' : '暂无记录。网关完成请求或转发后，记录会显示在这里。' }}</span>
        </div>
      </section>
    </template>

    <template v-else-if="metrics">
      <section class="cards" aria-label="运行指标">
        <article class="panel metric">
          <header>累计请求 <span class="symbol"><ChartNoAxesColumn :size="16" /></span></header>
          <strong>{{ count(metrics.requests) }}</strong>
          <footer>启动至今 <i /> <span :class="{ danger: metrics.errors }">{{ count(metrics.errors) }} 次错误</span></footer>
        </article>
        <article class="panel metric">
          <header title="当前正在处理的请求与连接">当前活跃 <span class="symbol blue"><Cable :size="16" /></span></header>
          <strong>{{ count(metrics.active) }}</strong>
          <footer title="启动以来累计传输字节数">
            <ArrowDownLeft :size="13" />{{ bytes(metrics.bytesIn) }} <ArrowUpRight :size="13" />{{ bytes(metrics.bytesOut) }}
          </footer>
        </article>
        <article class="panel metric">
          <header title="按启动以来的耗时直方图估算">P95 延迟 <span class="symbol amber"><Timer :size="16" /></span></header>
          <strong>{{ metrics.requests ? delay(metrics.p95Ms) : '—' }} <small>ms</small></strong>
          <footer>P99 <i /> {{ metrics.requests ? delay(metrics.p99Ms) + ' ms' : '暂无样本' }}</footer>
        </article>
        <article class="panel metric">
          <header>常驻内存 <span class="symbol violet"><MemoryStick :size="16" /></span></header>
          <strong>{{ metrics.rssBytes ? fraction.format(metrics.rssBytes / 1048576) : '—' }} <small>MiB</small></strong>
          <footer><Clock3 :size="12" /> 已运行 {{ uptime(metrics.uptimeSeconds) }}</footer>
        </article>
      </section>
      <div class="split">
        <Traffic :series="metrics.series" />
        <section class="panel resources">
          <header><h2>已发布资源</h2><span class="badge mono">v{{ ctx.revision }}</span></header>
          <button v-for="item in resources" :key="item.page" @click="ctx.navigate(item.page)">
            <component :is="item.icon" :size="16" />{{ item.name }}
            <span class="spacer" /><b>{{ count(item.total) }}</b><ChevronRight :size="14" />
          </button>
        </section>
        <section class="panel ranking">
          <header><h2>路由访问排行</h2><button class="link" @click="ctx.navigate('logs')">查看日志<ArrowRight :size="14"/></button></header>
          <div v-if="topRoutes.length" class="table-wrap">
            <table aria-label="按累计访问次数排序的前五条路由">
              <thead><tr><th>路由</th><th>请求量</th><th>错误</th><th>出站流量</th></tr></thead>
              <tbody>
                <tr v-for="item in topRoutes" :key="item.id">
                  <td class="clip" :title="item.id">{{ item.id }}</td>
                  <td class="volume">
                    <span>{{ count(item.requests) }}</span>
                    <div><i :style="{width: 100 * item.requests / (topRoutes[0]?.requests || 1) + '%'}" /></div>
                  </td>
                  <td :class="{ danger: item.errors }">{{ count(item.errors) }}</td>
                  <td>{{ bytes(item.bytesOut) }}</td>
                </tr>
              </tbody>
            </table>
          </div>
          <div v-else class="blank">
            <Globe2 :size="22" />
            <span>{{ published.routes.length ? '完成首次访问后，这里会按请求量显示路由。' : '发布站点或转发规则后即可接收流量。' }}</span>
            <button v-if="!published.routes.length && ctx.role !== 'viewer'" class="btn small" @click="ctx.navigate('sites')">前往网站管理<ArrowRight :size="13" /></button>
          </div>
        </section>
        <section class="panel endpoints">
          <header>
            <h2 title="按网关调度器的摘除状态统计，未摘除不代表探测成功。">上游节点</h2>
            <span class="badge" :class="unhealthy.length ? 'warn' : health.length ? 'ok' : ''">
              {{ health.length ? (health.length - unhealthy.length) + ' / ' + health.length + ' 可调度' : '未配置' }}
            </span>
          </header>
          <div v-if="health.length" class="nodes">
            <div v-for="node in health" :key="node.service + '/' + node.endpoint">
              <div class="node-label">
                <b class="clip" :title="node.service">{{ node.service }}</b>
                <span class="clip muted mono" :title="node.endpoint">{{ node.endpoint }}</span>
              </div>
              <span :class="node.healthy ? 'serving' : 'danger'"><i />{{ node.healthy ? '可调度' : '已摘除' }}</span>
            </div>
          </div>
          <div v-else class="blank">
            <Activity :size="22" />
            <span>暂无上游节点</span>
            <button class="link" @click="ctx.navigate('services')">查看上游服务<ArrowRight :size="14" /></button>
          </div>
        </section>
      </div>
    </template>
  </div>
</template>

<style scoped>
.overview { min-width:0; container-type:inline-size; font-variant-numeric:tabular-nums }
.overview h2 { font-size:15px; font-weight:620; letter-spacing:.01em }
.overview header, .metric footer, .blank, .alert, .caption, .nodes > div, .nodes > div > span { display:flex;align-items:center }
.overview header { justify-content:space-between; gap:8px }
.overview section, .cards article { min-width:0 }
.link { font-size:12.5px; font-weight:550; color:var(--green); gap:5px }
.link:hover { text-decoration:underline; text-underline-offset:3px }
.danger,.alert { color:var(--danger) }
.alert { gap:10px; padding:14px 16px; margin-bottom:16px; background:#fff8f7; border-color:#f7d7d3 }
.alert span { flex:1; overflow-wrap:anywhere }
.blank { flex-direction:column; justify-content:center; gap:11px; color:var(--muted); font-size:13px; text-align:center; min-height:155px; flex:1; padding:24px 18px 32px }
.blank > svg { color:#89a199 }
.cards,.split { display:grid; gap:16px }
.cards { grid-template-columns:repeat(4,minmax(0,1fr)); margin-bottom:16px }
.metric { padding:15px 18px 16px }
.metric header { color:#516466; font-size:13px; font-weight:550 }
.symbol { width:28px; height:28px; display:grid; place-items:center; border-radius:8px; color:var(--green); background:var(--soft) }
.symbol.blue { color:#3569b2; background:#edf4fd }
.symbol.amber { color:#a46528; background:#fff5e7 }
.symbol.violet { color:#6e58b5; background:#f2effc }
.metric strong { display:block; margin:5px 0 7px; line-height:1.2; letter-spacing:-.03em; font-size:clamp(22px,2.7cqw,30px); font-weight:620; overflow-wrap:anywhere }
.metric small { font-size:14px; font-weight:500; letter-spacing:0; color:var(--muted) }
.metric footer { font-size:12px; color:var(--muted); gap:4px; flex-wrap:wrap }
.metric footer svg:nth-child(2) { margin-left:5px }
.metric footer i { width:3px; height:3px; border-radius:50%; background:#adbbbb; margin:0 3px }
.split { grid-template-columns:minmax(0,2.1fr) minmax(260px,1fr) }
.resources,.ranking,.endpoints { display:flex; flex-direction:column; overflow:hidden }
.split :is(.resources,.ranking,.endpoints) > header { padding:18px 20px 16px; min-height:61px }
.resources { padding:0 8px 8px; height:310px }
.split .resources > header { padding-inline:12px }
.resources > button { justify-content:flex-start; font-size:13px; gap:11px; padding:0 12px; margin:1px 0; flex:1; border-radius:7px; color:#425556 }
.resources > button + button { box-shadow:0 -1px #edf2f1 }
.resources > button:hover { background:var(--soft); color:var(--green) }
.resources svg { color:var(--muted) }
.resources svg:last-child { color:#91a19f }
.resources b { color:var(--text); font-size:14px; font-weight:600 }
.overview td,.overview th { white-space:nowrap }
.overview .mono { font-size:12px }
.clip { overflow:hidden; text-overflow:ellipsis; white-space:nowrap; max-width:100% }
td.clip { max-width:clamp(156px,21cqw,320px) }
.ranking td:first-child,.ranking th:first-child { padding-left:20px }
.ranking td:last-child,.ranking th:last-child { text-align:right; padding-right:20px }
.volume { min-width:104px; width:28% }
.volume > div { background:#e8f1ee; margin-top:4px; border-radius:8px; overflow:hidden; width:min(100%,140px) }
.volume i { display:block; height:3px; background:#41a484; border-radius:8px }
.nodes { max-height:281px; overflow:auto; padding:0 18px 6px }
.nodes > div { gap:10px; padding:9px 0; justify-content:space-between; font-size:13px }
.nodes > div + div { border-top:1px solid #edf2f1 }
.nodes > div > span { flex:none; gap:6px; font-size:12px }
.nodes i { width:6px; height:6px; border-radius:50%; background:currentColor }
.node-label { display:grid; min-width:0; gap:2px }
.serving { color:var(--green) }
.log-panel { overflow:hidden }
.log-panel .filters { flex-wrap:wrap; padding:16px 18px 12px; justify-content:flex-start }
.filters select { width:auto; min-width:108px; font-size:13px }
.lookup { display:flex; align-items:center; position:relative; flex:1 0 min(250px,100%); max-width:390px }
.lookup svg { position:absolute; left:10px; color:var(--muted) }
.lookup input { padding-left:33px; font-size:13px }
.caption { font-size:12px; color:var(--muted); padding:0 18px 12px; gap:12px; flex-wrap:wrap }
@container (max-width:830px) {
  .cards { grid-template-columns:repeat(2,minmax(0,1fr)) }
  .cards,.split { gap:12px }
  .cards { margin-bottom:12px }
  .split { grid-template-columns:minmax(0,1fr) }
  .resources { height:auto; display:grid; grid-template-columns:1fr 1fr }
  .resources > header { grid-column:1/-1 }
  .resources > button { min-height:40px }
  .resources > button + button { box-shadow:none }
  .lookup { max-width:none }
}
@container (max-width:520px) {
  .cards { gap:9px }
  .metric { padding:12px }
  .metric header { font-size:12px }
  .symbol { width:24px; height:24px; border-radius:6px }
  .metric footer { font-size:11px; gap:3px }
  .metric small { font-size:12px }
  .metric strong { font-size:21px }
  .resources > button { gap:6px; padding:0 9px }
  .filters .spacer { display:none }
  .lookup { flex-basis:100% }
  .filters select,.filters button { flex:1 }
  .log-panel .filters { padding:12px }
  .caption { padding-inline:12px }
}
</style>
