<script setup lang="ts">
import { computed, defineAsyncComponent, h, onBeforeUnmount, onMounted, ref, shallowRef, useId, watch } from 'vue'
import {
  ArrowRight, ChevronRight, CircleAlert, FileBadge, Layers3, LoaderCircle,
  Network, Route, Server, ServerOff,
} from 'lucide-vue-next'
import Traffic from './Traffic.vue'
import RolloutTraffic from './components/overview/RolloutTraffic.vue'
import FlowLimits from './components/overview/FlowLimits.vue'
import PoolPressure from './components/overview/PoolPressure.vue'
import PluginSummary from './components/overview/PluginSummary.vue'
import AggregateSummary from './components/overview/AggregateSummary.vue'
import { nodeSummary } from './components/overview/poolPressure'
import { minuteInWindow, type LogScope, type MinuteSample } from './components/overview/logFilter'
import { trendActivity } from './components/overview/dashboard'
import AccessLog from './components/overview/AccessLog.vue'
import Summary from './components/overview/Summary.vue'
import DashboardLinks from './components/overview/DashboardLinks.vue'
import Responses from './components/overview/Responses.vue'
import Insights from './components/overview/Insights.vue'
import SessionStats from './components/overview/SessionStats.vue'
import GrpcCalls from './components/overview/GrpcCalls.vue'
import Process from './components/overview/Process.vue'
import FirstRoute from './components/overview/FirstRoute.vue'
import Ranking from './components/overview/Ranking.vue'
import LlmPanel from './components/overview/LlmPanel.vue'
import { count, visibleSeries, type TrendKind } from './components/overview/display'
import type { Config, Context, GatewayMetrics } from './types'

const props = defineProps<{
  ctx: Context
  metrics: GatewayMetrics | null
  published: Config
  pending: boolean
  error: string
}>()
const emit = defineEmits<{ refresh: [] }>()
const HourlyPanel = defineAsyncComponent({
  loader: () => import('./components/overview/HourlyPanel.vue'),
  loadingComponent: { render: () => h('p', {class:'muted', role:'status'}, '正在加载小时历史…') },
  errorComponent: { render: () => h('p', {class:'gp-editing failed', role:'alert'}, '无法加载小时历史，请保留未发布的草案后刷新页面。') },
})
const historyOpen = ref(false)
const panelId = useId() + '-dashboard-'
const archive = computed(() => props.ctx.page === 'overview' && props.metrics?.hourly?.enabled
  ? props.metrics.hourly : undefined)
watch([() => props.ctx.page, () => props.ctx.username, () => props.ctx.role,
  () => props.metrics?.startedAt, () => archive.value?.retentionHours], () => { historyOpen.value = false })
const series = computed(() => props.metrics ? visibleSeries(props.metrics) : [])
const minutes = ref(60)
const points = computed(() => series.value.slice(-minutes.value))
const activity = computed(() => props.metrics && trendActivity(props.metrics, points.value))
const sessions = computed(() => props.metrics?.sessions?.filter(row => row.active || row.completed) ?? [])
const sessionOnly = computed(() => sessions.value.length > 0 && props.metrics?.http?.samples === 0)
const sessionPending = computed(() => sessionOnly.value && !props.metrics?.requests)
const activeOnly = computed(() => sessionPending.value || activity.value?.firstPending)
const preference = ref<TrendKind>()
const kind = computed({
  get:() => preference.value ?? (sessionPending.value || activity.value?.preferTraffic ? '流量' : '请求量'),
  set:(value:TrendKind) => { preference.value = value },
})
const firstRoute = computed(() => !props.published.routes.length && !props.published.listeners.length && !props.metrics?.requests && !sessions.value.length && !activeOnly.value)
const resources = computed(() => [
  { name: '监听器', icon: Network, page: 'listeners', total: props.published.listeners.length },
  { name: '服务', icon: Server, page: 'services', total: props.published.services.length },
  { name: '路由', icon: Route, page: 'routes', total: props.published.routes.length },
  { name: '证书', icon: FileBadge, page: 'certificates', total: props.published.certificates.length },
  { name: '策略', icon: Layers3, page: 'policies', total: props.published.policies.length },
])
const notes = computed(() => new Map(props.published.services.map(s => [s.id, s.note?.trim()])))
const health = computed(() => nodeSummary(props.metrics?.health ?? []))
const matching = computed(() => props.metrics?.revision == null || props.metrics.revision === props.ctx.revision)
// Pass dashboard drill-down only for this navigation. A later visit via
// the sidebar starts with all records, including after a browser back action.
const logScope = ref<LogScope>({})
const minute = shallowRef<MinuteSample>()
const logView = ref(0)
let timeout:number|undefined
function releaseMinute() {
  window.clearTimeout(timeout)
  minute.value = undefined
}
function resetLogs() {
  releaseMinute()
  logScope.value = {}
  // Drop any open diagnosis or manually paused list with the old sample.
  logView.value++
}
function expireMinute() {
  if (minute.value) resetLogs()
}
function openLogs(scope:string | LogScope) {
  logScope.value = typeof scope === 'string' ? {status:scope} : scope
  props.ctx.navigate('logs')
}
function openMinute(sample:MinuteSample) {
  if (!sample.retained || !props.metrics || !minuteInWindow(sample, props.metrics.series)) return
  releaseMinute()
  minute.value = sample
  timeout = window.setTimeout(expireMinute, 60 * 60 * 1000)
  openLogs('error')
}
watch(() => props.ctx.page, page => { if (page !== 'logs') resetLogs() })
watch([() => props.ctx.username, () => props.ctx.role], resetLogs)
watch(() => props.metrics, (next, previous) => {
  if (!next || (previous && (previous.startedAt !== next.startedAt || next.uptimeSeconds < previous.uptimeSeconds))) {
    resetLogs()
  } else if (minute.value && !minuteInWindow(minute.value, next.series)) expireMinute()
})
onMounted(() => window.addEventListener('pagehide', expireMinute))
onBeforeUnmount(() => {
  window.removeEventListener('pagehide', expireMinute)
  releaseMinute()
})
</script>

<template>
  <div class="overview">
    <div v-if="error" class="panel alert" role="alert">
      <CircleAlert :size="17" />
      <span>{{ metrics ? '刷新失败，当前仍显示上次采样。' : '无法获取运行指标。' }}{{ error }}</span>
      <button class="btn small" :disabled="pending" @click="emit('refresh')">重试</button>
    </div>
    <div v-if="!metrics && !error" class="panel blank" role="status"><LoaderCircle class="gp-spin" :size="18" />正在读取运行指标</div>
    <div v-if="archive" class="period">
      <div role="group" aria-label="统计时段">
        <button :aria-pressed="!historyOpen" @click="historyOpen=false">实时概览</button>
        <button :aria-pressed="historyOpen" @click="historyOpen=true">小时历史</button>
      </div>
      <span v-if="archive.status==='degraded'" class="maintenance"><CircleAlert :size="14"/>归档异常</span>
    </div>
    <AccessLog v-if="metrics && ctx.page === 'logs'" :key="logView" :metrics="metrics" :published="published"
               :initial="logScope" :minute="minute" :revision="ctx.revision" @release="releaseMinute" />
    <HourlyPanel v-else-if="archive && historyOpen" :status="archive" :api="ctx.api" />
    <div v-else-if="metrics" class="dashboard">
      <Summary v-model="kind" :metrics="metrics" :series="series" :interactive="!firstRoute">
        <DashboardLinks v-if="!firstRoute" :metrics="metrics" :excluded="health.excluded"
                        :prefix="panelId" @errors="openLogs('error')" />
      </Summary>
      <div v-if="firstRoute" class="split">
        <FirstRoute :ctx="ctx" />
        <Process :metrics="metrics" />
      </div>
      <template v-else>
        <div class="split" :class="{solo:activeOnly}">
          <Traffic :key="logView" v-model="kind" v-model:minutes="minutes" :points="points" :http="!!metrics.http"
                   :logs="metrics.logs" :pending="activity?.pending" @minute="openMinute" />
          <Responses v-if="!activeOnly" :metrics="metrics" @logs="openLogs" />
        </div>
        <div :class="activeOnly ? ['split',{solo:!sessionOnly}] : 'insights'">
          <SessionStats v-if="sessionOnly" :sessions="sessions" :id="panelId+'sessions'" tabindex="-1" />
          <Insights v-if="!activeOnly" :metrics="metrics" :session-only="sessionOnly" />
          <Process :metrics="metrics" :id="panelId+'process'" tabindex="-1" aria-label="网关进程" />
        </div>
        <div v-if="(!sessionOnly && sessions.length) || metrics.grpc?.requests" class="transports">
          <SessionStats v-if="!sessionOnly && sessions.length" :sessions="sessions" :paired="(metrics.grpc?.statuses.length ?? 0) > 2"
                        :id="panelId+'sessions'" tabindex="-1" />
          <GrpcCalls v-if="metrics.grpc?.requests" :grpc="metrics.grpc" @logs="openLogs" />
        </div>
      </template>
      <RolloutTraffic v-if="!firstRoute && matching" :published="published" :revision="ctx.revision" :logs="metrics.logs" @logs="openLogs" />
      <FlowLimits v-if="metrics.serviceLimits?.length || metrics.consumers?.length" :metrics="metrics" @logs="openLogs" />
      <AggregateSummary v-if="metrics.aggregate" :stats="metrics.aggregate" @logs="openLogs"/>
      <LlmPanel v-if="metrics.llm && (metrics.llm.requests > 0 || (metrics.llm.activeStreams ?? 0) > 0)" :llm="metrics.llm"
                :services="matching ? published.services : []" :id="panelId+'streams'" tabindex="-1" />
      <div v-if="!firstRoute || health.rows.length" class="split" :class="{solo:activeOnly}">
        <Ranking v-if="!activeOnly" :metrics="metrics" :ctx="ctx" :published="published" @logs="openLogs" />
        <section class="panel endpoints" :id="panelId+'nodes'" tabindex="-1" aria-label="上游节点">
          <header>
            <h2 title="按网关调度器的摘除状态统计，未摘除不代表探测成功。">上游节点</h2>
            <span class="badge" :class="health.excluded || health.draining ? 'warn' : health.rows.length ? 'ok' : ''">
              {{ health.rows.length ? health.serving + ' / ' + health.rows.length + ' 可调度' : '未配置' }}
            </span>
          </header>
          <div v-if="health.rows.length" class="nodes">
            <div v-for="node in health.rows" :key="node.service + '/' + node.endpoint">
              <span class="server" :class="{offline: !node.healthy && !node.drain, draining: node.drain}"><Server :size="16" /></span>
              <div class="node-label">
                <b class="clip" :title="node.service">{{ node.service }} <small v-if="matching && notes.get(node.service)">· {{ notes.get(node.service) }}</small></b>
                <span class="clip muted mono" :title="node.endpoint">{{ node.endpoint }}</span>
              </div>
              <div class="node-status">
                <span :class="node.drain ? 'maintenance' : node.healthy ? 'serving' : 'danger'"><i />{{ node.drain ? '维护中' : node.healthy ? '可调度' : '已摘除' }}</span>
                <small v-if="node.inFlight != null">在途 {{ count(node.inFlight) }}</small>
              </div>
            </div>
          </div>
          <div v-else class="blank"><ServerOff :size="20" />暂无上游节点</div>
          <footer>
            <button class="link" @click="ctx.navigate('services')">查看上游服务<ArrowRight :size="13" /></button>
            <span v-if="health.draining" class="maintenance">{{ health.draining }} 个维护中</span>
            <span v-if="health.excluded" class="danger">{{ health.excluded }} 个已摘除</span>
          </footer>
        </section>
      </div>
      <PoolPressure v-if="metrics.upstreamPools" :metrics="metrics" @logs="openLogs" />
      <PluginSummary v-if="metrics.plugins" :stats="metrics.plugins" @logs="openLogs" :id="panelId+'plugins'" tabindex="-1" />
      <section class="panel resources">
        <header><h2>已发布资源</h2><span class="badge mono">v{{ ctx.revision }}</span></header>
        <button v-for="item in resources" :key="item.page" @click="ctx.navigate(item.page)">
          <component :is="item.icon" :size="16" />{{ item.name }}
          <span class="spacer" /><b>{{ count(item.total) }}</b><ChevronRight :size="14" />
        </button>
      </section>
    </div>
  </div>
</template>

<style scoped>
.overview { min-width:0; container:overview / inline-size; --gap:16px; font-variant-numeric:tabular-nums }
.period,.period > * { display:flex; gap:5px; align-items:center }
.period { margin-bottom:14px; gap:12px; flex-wrap:wrap; font-size:12px }
.period > div { background:#e8eef8; border-radius:10px; padding:4px }
.period button { height:30px; padding:0 14px; font-size:13px; font-weight:550; color:#526683; border-radius:7px }
.period button:hover { color:var(--blue) }
.period button[aria-pressed=true] { color:var(--blue); background:white; box-shadow:0 1px 4px #243e791e }
.overview h2 { font-size:15px; letter-spacing:.01em }
.overview header,.endpoints footer,.blank,.alert,.nodes > div,.nodes > div > span { display:flex;align-items:center }
.overview header,.endpoints footer { justify-content:space-between; gap:8px }
.overview section { min-width:0 }
.link { font-size:12px; font-weight:550; color:var(--blue); gap:5px }
.link:hover { text-decoration:underline; text-underline-offset:3px }
.danger,.alert { color:var(--danger) }
.alert { gap:10px; padding:14px 16px; margin-bottom:16px; background:#fff8f7; border-color:#f7d7d3 }
.alert span { flex:1; overflow-wrap:anywhere }
.blank { flex-direction:column; justify-content:center; gap:11px; color:var(--muted); font-size:13px; text-align:center; min-height:130px; flex:1; padding:18px }
.blank > svg { color:#7392c6 }
.dashboard,.split,.insights { display:grid; gap:var(--gap); min-width:0 }
.dashboard { grid-template-columns:minmax(0,1fr) }
.dashboard [tabindex="-1"] { scroll-margin-top:calc(var(--top-size,62px) + 14px) }
.split { grid-template-columns:minmax(0,1fr) max(310px,calc((100% - 2 * var(--gap)) / 3)) }
.split.solo { grid-template-columns:minmax(0,1fr) }
.insights { grid-template-columns:repeat(3,minmax(0,1fr)) }
.transports { display:grid; grid-template-columns:repeat(auto-fit,minmax(min(100%,370px),1fr)); gap:var(--gap) }
.endpoints { display:flex; flex-direction:column; overflow:hidden }
.endpoints > header { padding:18px 20px 12px }
.endpoints footer { padding:8px 20px; border-top:1px solid var(--subline); min-height:48px; font-size:12px; flex-wrap:wrap }
.resources { display:grid; align-items:center; grid-template-columns:auto repeat(5,minmax(0,1fr)); gap:8px; padding:12px 14px }
.resources header { padding-inline:6px 12px }
.resources button { font-size:13px; gap:8px; padding:10px; border-radius:7px; color:#42567b }
.resources button:hover { background:var(--soft); color:var(--blue) }
.resources svg { color:var(--blue) }
.resources svg:last-child { color:#91a1bb }
.resources b { color:var(--text); font-size:14px; font-weight:600 }
.overview .mono { font-size:12px }
.clip { overflow:hidden; text-overflow:ellipsis; white-space:nowrap; max-width:100% }
.nodes { contain:size; min-height:128px; flex:1; overflow:auto; padding:0 20px 6px; scrollbar-width:thin }
.nodes > div { gap:10px; padding:10px 0; font-size:13px }
.nodes > div + div { border-top:1px solid var(--subline) }
.nodes > div > span { flex:none; gap:6px; font-size:12px }
.nodes i { width:6px; height:6px; border-radius:50%; background:currentColor }
.nodes .server { width:32px; height:32px; justify-content:center; background:var(--soft); color:var(--blue); border-radius:9px }
.nodes .offline { color:var(--danger); background:#fff1ed }
.nodes .draining { color:#995c14; background:#fff4df }
.maintenance { color:#995c14 }
.node-status { display:grid; justify-items:end; font-size:12px }
.node-status span { display:flex; align-items:center; gap:6px }
.node-status small { font-size:11px; color:var(--muted) }
.node-label { display:grid; flex:1; min-width:0; gap:2px }
.node-label small { color:var(--muted); font-size:12px; font-weight:400 }
.serving { color:#127e72 }
@container overview (max-width:990px) {
  .resources { grid-template-columns:repeat(5,minmax(0,1fr)) }
  .resources header { grid-column:1/-1 }
}
@container overview (max-width:920px) {
  .dashboard { --gap:12px }
  .split { grid-template-columns:minmax(0,1fr) 284px }
  .resources button { gap:5px; padding:8px 5px }
  .nodes,.endpoints > header,.endpoints footer { padding-inline:14px }
}
@container overview (max-width:740px) {
  .nodes { contain:none; min-height:0; max-height:318px }
  .insights { grid-template-columns:repeat(2,minmax(0,1fr)) }
  .insights > :first-child { grid-column:1/-1 }
  .split { grid-template-columns:minmax(0,1fr) }
  .resources { grid-template-columns:repeat(3,minmax(0,1fr)) }
}
@container overview (max-width:550px) {
  .insights { grid-template-columns:minmax(0,1fr) }
  .resources { grid-template-columns:repeat(2,minmax(0,1fr)) }
}
</style>
