<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import {
  Activity, ArrowRight, ChevronRight, CircleAlert, Download, FileBadge, Globe2, Layers3,
  LoaderCircle, Network, Pause, Play, Route, Search, Server, X,
} from 'lucide-vue-next'
import Traffic from './Traffic.vue'
import Summary from './components/overview/Summary.vue'
import Responses from './components/overview/Responses.vue'
import Insights from './components/overview/Insights.vue'
import { bytes, compact, count, precise as delay, visibleSeries } from './components/overview/display'
import type { Config, Context, GatewayMetrics, LogEntry } from './types'

const props = defineProps<{
  ctx: Context
  metrics: GatewayMetrics | null
  published: Config
  pending: boolean
  error: string
}>()
const emit = defineEmits<{ refresh: [] }>()

const timestamp = new Intl.DateTimeFormat('zh-CN', {
  month: '2-digit', day: '2-digit', hour: '2-digit', minute: '2-digit', second: '2-digit',
  fractionalSecondDigits: 3, hourCycle: 'h23',
})
const displayTime = (time: string) => Number.isFinite(Date.parse(time)) ? timestamp.format(Date.parse(time)) : '—'
const series = computed(() => props.metrics ? visibleSeries(props.metrics) : [])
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
      <div class="dashboard">
        <Summary :metrics="metrics" :series="series" />
        <div class="split">
          <Traffic :series="series" />
          <Responses :metrics="metrics" @logs="ctx.navigate('logs')" />
        </div>
        <div class="insights"><Insights :metrics="metrics" /></div>
        <div class="split">
          <section class="panel ranking">
            <header><h2>路由访问排行</h2><button class="link" @click="ctx.navigate('routes')">查看路由<ArrowRight :size="14"/></button></header>
            <div v-if="topRoutes.length" class="table-wrap">
              <table aria-label="按累计访问次数排序的前五条路由">
                <thead><tr><th>路由</th><th>请求量</th><th>错误</th><th>出站流量</th></tr></thead>
                <tbody>
                  <tr v-for="(item, i) in topRoutes" :key="item.id">
                    <td class="clip" :title="item.id"><span class="order">{{ i + 1 }}</span>{{ item.id }}</td>
                    <td class="volume" data-label="请求量" :title="count(item.requests)">
                      <span>{{ item.requests >= 1000000 ? compact(item.requests) : count(item.requests) }}</span>
                      <div><i :style="{width: 100 * item.requests / (topRoutes[0]?.requests || 1) + '%'}" /></div>
                    </td>
                    <td :class="{ danger: item.errors }" data-label="错误" :title="count(item.errors)">{{ item.errors >= 1000000 ? compact(item.errors) : count(item.errors) }}</td>
                    <td data-label="出站流量">{{ bytes(item.bytesOut) }}</td>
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
        <section class="panel resources">
          <header><h2>已发布资源</h2><span class="badge mono">v{{ ctx.revision }}</span></header>
          <button v-for="item in resources" :key="item.page" @click="ctx.navigate(item.page)">
            <component :is="item.icon" :size="16" />{{ item.name }}
            <span class="spacer" /><b>{{ count(item.total) }}</b><ChevronRight :size="14" />
          </button>
        </section>
      </div>
    </template>
  </div>
</template>

<style scoped>
.overview { min-width:0; container:overview / inline-size; --gap:16px; font-variant-numeric:tabular-nums }
.overview h2 { font-size:15px; font-weight:620; letter-spacing:.01em }
.overview header, .blank, .alert, .caption, .nodes > div, .nodes > div > span { display:flex;align-items:center }
.overview header { justify-content:space-between; gap:8px }
.overview section { min-width:0 }
.link { font-size:12.5px; font-weight:550; color:var(--blue); gap:5px }
.link:hover { text-decoration:underline; text-underline-offset:3px }
.danger,.alert { color:var(--danger) }
.alert { gap:10px; padding:14px 16px; margin-bottom:16px; background:#fff8f7; border-color:#f7d7d3 }
.alert span { flex:1; overflow-wrap:anywhere }
.blank { flex-direction:column; justify-content:center; gap:11px; color:var(--muted); font-size:13px; text-align:center; min-height:155px; flex:1; padding:24px 18px 32px }
.blank > svg { color:#7392c6 }
.dashboard,.split,.insights { display:grid; gap:var(--gap); min-width:0 }
.dashboard { grid-template-columns:minmax(0,1fr) }
.split { grid-template-columns:minmax(0,2fr) minmax(320px,1fr) }
.insights { grid-template-columns:repeat(3,minmax(0,1fr)) }
.ranking { container:ranking / inline-size }
.ranking,.endpoints { display:flex; flex-direction:column; overflow:hidden }
.split :is(.ranking,.endpoints) > header { padding:18px 20px 16px; min-height:61px }
.resources { display:grid; align-items:center; grid-template-columns:auto repeat(5,minmax(0,1fr)); gap:8px; padding:12px 14px }
.resources header { padding-inline:6px 12px }
.resources button { font-size:13px; gap:8px; padding:10px; border-radius:7px; color:#42567b }
.resources button:hover { background:var(--soft); color:var(--blue) }
.resources svg { color:var(--blue) }
.resources svg:last-child { color:#91a1bb }
.resources b { color:var(--text); font-size:14px; font-weight:600 }
.order { display:inline-grid; place-items:center; border-radius:6px; width:21px; height:21px; margin-right:10px; font-size:12px; color:var(--muted); background:var(--bg) }
tr:nth-child(-n+3) .order { color:var(--blue); background:var(--soft); font-weight:600 }
.overview td,.overview th { white-space:nowrap }
.overview .mono { font-size:12px }
.clip { overflow:hidden; text-overflow:ellipsis; white-space:nowrap; max-width:100% }
td.clip { max-width:clamp(156px,21cqw,320px) }
.ranking td:first-child,.ranking th:first-child { padding-left:20px }
.ranking td:last-child,.ranking th:last-child { text-align:right; padding-right:20px }
.volume { min-width:104px; width:28% }
.volume > div { background:#edf2fa; margin-top:4px; border-radius:8px; overflow:hidden; width:min(100%,140px) }
.volume i { display:block; height:3px; background:linear-gradient(90deg,#3475f3,#78b3ff); border-radius:8px }
.nodes { max-height:281px; overflow:auto; padding:0 18px 6px }
.nodes > div { gap:10px; padding:9px 0; justify-content:space-between; font-size:13px }
.nodes > div + div { border-top:1px solid var(--subline) }
.nodes > div > span { flex:none; gap:6px; font-size:12px }
.nodes i { width:6px; height:6px; border-radius:50%; background:currentColor }
.node-label { display:grid; min-width:0; gap:2px }
.serving { color:var(--blue) }
.log-panel { overflow:hidden }
.log-panel .filters { flex-wrap:wrap; padding:16px 18px 12px; justify-content:flex-start }
.filters select { width:auto; min-width:108px; font-size:13px }
.lookup { display:flex; align-items:center; position:relative; flex:1 0 min(250px,100%); max-width:390px }
.lookup svg { position:absolute; left:10px; color:var(--muted) }
.lookup input { padding-left:33px; font-size:13px }
.caption { font-size:12px; color:var(--muted); padding:0 18px 12px; gap:12px; flex-wrap:wrap }
@container (max-width:990px) {
  .resources { grid-template-columns:repeat(5,minmax(0,1fr)) }
  .resources header { grid-column:1/-1 }
}
@container overview (max-width:920px) {
  .dashboard { --gap:12px }
  .split { grid-template-columns:minmax(0,1fr) 284px }
  .resources button { gap:5px; padding:8px 5px }
  .lookup { max-width:none }
}
@container overview (max-width:699px) {
  .insights { grid-template-columns:repeat(2,minmax(0,1fr)) }
  .insights > :first-child { grid-column:1/-1 }
  .split { grid-template-columns:minmax(0,1fr) }
  .resources { grid-template-columns:repeat(3,minmax(0,1fr)) }
}
@container ranking (width < 580px) {
  .ranking td,.ranking th { font-size:12px; padding-inline:8px }
  .ranking .order { margin-right:5px }
  .ranking .volume { min-width:72px; width:23% }
  .ranking td.clip { max-width:33cqw }
}
@container ranking (width < 395px) {
  .ranking table,.ranking tbody { display:block }
  .ranking thead { position:absolute; clip-path:inset(50%) }
  .ranking tr { display:grid; grid-template-columns:1fr 1fr 1fr; padding:9px 16px }
  .ranking td,.ranking td:first-child,.ranking td:last-child { padding:0 }
  .ranking td.clip { grid-column:1/-1; padding-bottom:7px; max-width:none; font-weight:550 }
  .ranking .volume { width:86%; min-width:0 }
  .ranking td::before { content:attr(data-label); display:block; color:var(--muted); font-size:11px }
}
@container overview (max-width:550px) {
  .insights { grid-template-columns:minmax(0,1fr) }
  .resources { grid-template-columns:repeat(2,minmax(0,1fr)) }
  .filters .spacer { display:none }
  .lookup { flex-basis:100% }
  .filters select,.filters button { flex:1 }
  .log-panel .filters { padding:12px }
  .caption { padding-inline:12px }
}
</style>
