<script setup lang="ts">
import { computed, inject, ref, shallowRef, watch } from 'vue'
import {
  Activity, ArrowRight, ChevronLeft, ChevronRight, CirclePlay, CopyPlus, FileKey2, Layers3,
  Network, Pencil, Plus, RefreshCw, Route as RouteIcon, Server,
} from 'lucide-vue-next'
import type { Config, Context, GatewayMetrics, Route } from '../../types'
import { sessionDuration } from '../overview/display'
import { failed, grpcLabel, reasonLabel } from '../overview/logFilter'
import { requestNavigation } from '../overview/requestFocus'
import { address, collectSites, describeTarget, routeBehavior, type Site } from './resources'
import { siteCoverage, siteReadings, siteResources, type CertificateInfo } from './siteInsight'
import SiteCopy from './SiteCopy.vue'
import SourceList from './SourceList.vue'
import TrafficSplit from './TrafficSplit.vue'

const props = defineProps<{ ctx: Context, site: Site, published?: Config, copying: boolean }>()
const emit = defineEmits<{
  edit:[route?: Route], simulate:[route: Route], copy:[], cancel:[], save:[config:Config, message:string]
}>()
const allowed = computed(() => props.ctx.role !== 'viewer')
const published = computed(() => props.published ?? (!props.ctx.dirty ? props.ctx.config : undefined))
const liveSite = computed(() => published.value && collectSites(published.value).find(s => s.id === props.site.id))
const resources = computed(() => siteResources(props.site.routes, props.ctx.config))
const services = computed(() => props.ctx.config.services.filter(s => resources.value.services.has(s.id)))
const policies = computed(() => props.ctx.config.policies.filter(p => resources.value.policies.has(p.id)))
const tls = computed(() => props.site.listener.protocol === 'https')
const metrics = shallowRef<GatewayMetrics>()
const certs = shallowRef<CertificateInfo[]>()
const refreshing = ref(false)
const request = ref(0)
const sampled = ref('')
const readings = computed(() => metrics.value && liveSite.value && published.value &&
  siteReadings(liveSite.value, published.value, props.ctx.revision, metrics.value, failed))
const failure = computed(() => readings.value?.latestError)
const requests = inject(requestNavigation)
const coverage = computed(() => siteCoverage(props.site.host, props.site.listener, props.ctx.config,
  published.value, props.ctx.revision, certs.value))
const index = ref(0)
const batch = 6
const nodeIndex = ref(0)
const nodeBatch = 12
const railLimit = 12
const visible = computed(() => props.site.routes.slice(index.value, index.value + batch))
function target(rule: Route) {
  if (rule.action === 'redirect') return rule.redirect.split(/[?#]/,1)[0]
  return describeTarget(rule)
}

// One snapshot per open or refresh. Do not poll all sites. Ignore any late
// response after navigating away or replacing the selected revision.
watch([() => props.site.id, () => props.ctx.revision, request], async (_, __, onCleanup) => {
  let current = true
  onCleanup(() => { current = false })
  metrics.value = certs.value = undefined
  nodeIndex.value = 0
  refreshing.value = true
  sampled.value = ''
  const requests = []
  if (!props.copying && liveSite.value)
    requests.push(props.ctx.api<GatewayMetrics>('/metrics').then(data => {
      if (current) metrics.value = data
    }))
  if (tls.value) requests.push(props.ctx.api<CertificateInfo[]>('/certificates').then(data => {
    if (current) certs.value = data
  }))
  await Promise.allSettled(requests)
  if (!current) return
  refreshing.value = false
  if (metrics.value) sampled.value = new Date().toLocaleTimeString('zh-CN', { hour12:false })
}, { immediate:true })
</script>

<template>
  <SiteCopy v-if="copying && allowed" :config="ctx.config" :site="site" :revision="ctx.revision" :dirty="ctx.dirty"
    :published="published" :certificates="certs" :loading="refreshing" @save="(cfg, message) => emit('save', cfg, message)"
    @cancel="emit('cancel')"/>
  <div v-else class="net-form net-compose">
    <div class="net-main">
      <section class="live" aria-label="线上采样">
        <header>
          <h3><Activity :size="16"/>线上采样 <small>v{{ ctx.revision }}</small></h3>
          <button v-if="liveSite || tls" type="button" :disabled="refreshing" aria-label="刷新站点采样" @click="request++">
            {{ refreshing ? '读取中' : sampled || '刷新' }} <RefreshCw :size="13" :class="{'gp-spin':refreshing}"/>
          </button>
        </header>
        <p v-if="!published" class="message">未读取到生效配置，无法核对站点数据。</p>
        <p v-else-if="!liveSite" class="message">此入口和域名尚未发布，暂无线上样本。</p>
        <template v-else-if="readings">
          <div class="stats">
            <div>请求样本<b>{{ readings.count }}</b></div>
            <div>错误样本<b :class="{danger:readings.errors}">{{ readings.count ? readings.errors : '—' }}</b></div>
            <div>最慢耗时<b :title="readings.slowestMs == null ? undefined : readings.slowestMs + ' ms'">{{ sessionDuration(readings.slowestMs ?? 0, readings.count) }}</b></div>
            <div>可调度节点<b :class="{danger:readings.nodes.length && !readings.serving}">{{ readings.nodes.length ? readings.serving + ' / ' + readings.nodes.length : '—' }}</b></div>
          </div>
          <p>只统计网关最近 100 条记录中命中本站已发布路由的请求。</p>
          <div v-if="failure" class="incident">
            <span>最近错误</span>
            <b>{{ failure.status }}<template v-if="failure.grpcStatus"> · gRPC {{ grpcLabel(failure.grpcStatus) }}</template> · {{ reasonLabel(failure.reason) || '原因未记录' }}</b>
            <span>{{ failure.route }}{{ failure.upstream && failure.upstream !== '-' ? ' → ' + failure.upstream : '' }}</span>
            <code v-if="failure.requestId">ID {{ failure.requestId }}</code>
            <button v-if="requests" type="button" @click="requests.open(failure)">
              {{ failure.requestId ? '诊断请求' : '查看同路由记录' }} <ArrowRight :size="13"/>
            </button>
            <button v-else type="button" @click="ctx.navigate('logs')">全部日志 <ArrowRight :size="13"/></button>
          </div>
          <details v-if="readings.nodes.length">
            <summary>上游调度与在途请求</summary>
            <p>服务可能由多个站点共用。可调度不代表探测成功。</p>
            <div class="nodes">
              <div v-for="node in readings.nodes.slice(nodeIndex,nodeIndex+nodeBatch)" :key="node.service + '/' + node.endpoint">
                <span>{{ node.service }} · {{ node.endpoint }}</span>
                <span v-if="node.inFlight != null">在途 {{ node.inFlight }}</span>
                <strong :class="node.drain ? 'warning' : node.healthy ? 'ok' : 'danger'">
                  {{ node.drain ? '维护中' : node.healthy ? '可调度' : '已摘除' }}
                </strong>
              </div>
            </div>
            <div v-if="readings.nodes.length > nodeBatch" class="pager">
              <button class="net-icon" aria-label="上一组节点" :disabled="!nodeIndex" @click="nodeIndex -= nodeBatch"><ChevronLeft :size="15"/></button>
              {{ nodeIndex+1 }}–{{ Math.min(nodeIndex+nodeBatch,readings.nodes.length) }} / {{ readings.nodes.length }}
              <button class="net-icon" aria-label="下一组节点" :disabled="nodeIndex+nodeBatch >= readings.nodes.length" @click="nodeIndex += nodeBatch"><ChevronRight :size="15"/></button>
            </div>
            <div v-if="readings.limits.length">
              <p v-for="limit in readings.limits.slice(0,railLimit)" :key="limit.service">
                {{ limit.service }} · 服务并发 {{ limit.inFlight }} / {{ limit.maxInFlight }}
              </p>
              <button v-if="readings.limits.length > railLimit" type="button" @click="ctx.navigate('overview')">查看全部服务保护 <ArrowRight :size="13"/></button>
            </div>
          </details>
        </template>
        <p v-else-if="refreshing" class="message" role="status">正在核对线上版本…</p>
        <p v-else-if="!metrics" class="message warning" role="alert">未读取到运行指标，请刷新重试。</p>
        <p v-else-if="metrics.ready === false" class="message warning" role="status">网关尚未就绪，请先核对生效配置。</p>
        <p v-else class="message warning" role="status">采样版本与页面基线无法核对。请先导出草案，再重新加载配置。</p>
      </section>

      <div class="section-title">
        <h3><RouteIcon :size="16"/>{{ ctx.dirty ? '草案路由' : '关联路由' }} · {{ site.routes.length }}</h3>
        <div v-if="site.routes.length > batch" class="pager">
          <button class="net-icon" aria-label="上一组路由" :disabled="!index" @click="index -= batch"><ChevronLeft :size="15"/></button>
          {{ index+1 }}–{{ index+visible.length }}
          <button class="net-icon" aria-label="下一组路由" :disabled="index+batch >= site.routes.length" @click="index += batch"><ChevronRight :size="15"/></button>
        </div>
      </div>
      <div class="rules">
        <div v-for="r in visible" :key="r.id" class="rule">
          <div class="rule-head">
            <div>
              <span class="method">{{ r.methods.join(' · ') || '全部方法' }}</span>
              <b>{{ r.exactPath ? '精确 ' : '' }}{{ r.pathPrefix }}</b>
            </div>
            <div class="actions">
              <button class="net-icon" type="button" title="试算" aria-label="试算" @click="emit('simulate', r)"><CirclePlay :size="16"/></button>
              <button v-if="allowed" class="net-icon" type="button" title="编辑路由" aria-label="编辑路由" @click="emit('edit', r)"><Pencil :size="15"/></button>
            </div>
          </div>
          <div>{{ r.id }} <span v-if="r.note" class="rule-note">· {{ r.note }}</span></div>
          <p>{{ routeBehavior(r) }} → {{ target(r) }}</p>
          <SourceList v-if="r.aggregate" :value="r.aggregate"/>
          <p v-if="r.requestId || r.policyIds.length">
            {{ r.requestId ? '生成请求 ID　' : '' }}{{ r.policyIds.length ? '策略　' + r.policyIds.join(' → ') : '' }}
          </p>
          <TrafficSplit v-if="r.canaryServiceId && r.canaryPercent" :primary="r.serviceId" :canary="r.canaryServiceId" :percent="r.canaryPercent"/>
        </div>
      </div>
    </div>
    <aside class="net-rail">
      <small class="config-tag">{{ ctx.dirty ? '当前草案 · 尚未发布' : '已发布配置 v' + ctx.revision }}</small>
      <section>
        <h3><Network :size="16"/>入口监听</h3>
        <b>{{ site.listener.id }}</b>
        <p>{{ site.listener.protocol.toUpperCase() }} · {{ address(site.listener.bind,site.listener.port) }}</p>
        <p v-if="site.listener.trustedProxies?.length">可信代理 · {{ site.listener.trustedProxies.length }} 项</p>
      </section>
      <section v-if="tls">
        <h3><FileKey2 :size="16"/>证书名称核对</h3>
        <strong :class="{warning:coverage.state !== 'matched'}">{{ refreshing ? '读取中…' : coverage.text }}</strong>
        <p>入口绑定 {{ site.listener.certificateIds.join('、') || '暂无' }}。需另行确认客户端握手。</p>
        <button type="button" @click="ctx.navigate('certificates')">域名证书 <ArrowRight :size="13"/></button>
      </section>
      <section v-if="services.length">
        <h3><Server :size="16"/>上游服务 · {{ services.length }}</h3>
        <div v-for="s in services.slice(0,railLimit)" :key="s.id"><b>{{ s.id }}</b> <p>{{ s.note || s.protocol.toUpperCase() + ' · ' + s.endpoints.length + ' 个节点' }}</p></div>
        <button type="button" @click="ctx.navigate('services')">{{ services.length > railLimit ? '仅列前 12 项 · ' : '' }}上游服务 <ArrowRight :size="13"/></button>
      </section>
      <section v-if="policies.length">
        <h3><Layers3 :size="16"/>访问策略 · {{ policies.length }}</h3>
        <div v-for="p in policies.slice(0,railLimit)" :key="p.id">
          <b>{{ p.id }}</b><p v-if="p.note">{{ p.note }}</p><p v-if="p.plugin">插件 · {{ p.plugin.id }}</p>
        </div>
        <button type="button" @click="ctx.navigate('policies')">{{ policies.length > railLimit ? '仅列前 12 项 · ' : '' }}访问策略 <ArrowRight :size="13"/></button>
      </section>
      <section v-if="site.routes.some(r => r.action === 'ai')">
        <h3>模型部署 · {{ resources.targets.length }}</h3>
        <p v-if="!resources.targets.length">添加模型部署后才能发布 AI 路由。</p>
        <p v-for="t in resources.targets.slice(0,railLimit)" :key="t.id">{{ t.alias }} → {{ t.model }} · {{ t.serviceId }}</p>
        <p v-if="resources.targets.length > railLimit">仅列前 12 项</p>
        <button type="button" @click="ctx.navigate('ai')">前往 AI 网关 <ArrowRight :size="13"/></button>
      </section>
    </aside>
    <div class="net-foot">
      <button v-if="allowed" type="button" class="btn copy" @click="emit('copy')"><CopyPlus :size="15"/>复制站点</button>
      <button type="button" class="btn" @click="emit('cancel')">关闭</button>
      <button v-if="allowed" type="button" class="btn primary" @click="emit('edit')"><Plus :size="15"/>新增路由</button>
    </div>
  </div>
</template>

<style scoped>
.net-main { font-size:13px }
h3,.live header,.section-title,.rule-head,.actions,.pager,.nodes > div { display:flex;align-items:center;gap:8px }
h3 { font-size:14px;font-weight:630 }
h3 svg { color:var(--blue) }
h3 small,.config-tag,.method { font-size:12px;font-weight:560 }
h3 small { color:var(--blue) }
.live header,.section-title,.rule-head { justify-content:space-between }
.live { border:1px solid #dce7fb;border-radius:12px;padding:15px 16px;background:linear-gradient(116deg,#f8fbff,#edf4ff 96%) }
.live button,.net-rail button { color:var(--blue);font-size:12px;align-self:start;justify-self:start;min-height:24px }
.live button:hover,.net-rail button:hover { text-decoration:underline;text-underline-offset:3px }
.live p,.rule p,.net-rail p,.pager { color:var(--muted);font-size:12px;line-height:1.7 }
.live .message { margin-top:12px }
.stats { display:grid;grid-template-columns:repeat(4,minmax(0,1fr));gap:14px;margin:14px 0 10px;font-size:12px;color:#4c6387 }
.stats b { display:block;color:var(--navy);font-size:20px;line-height:1.4;font-weight:620;font-variant-numeric:tabular-nums }
.incident,.live details { border-top:1px solid #dce7fb;margin-top:12px;padding-top:11px }
.incident { display:flex;align-items:center;gap:5px 10px;flex-wrap:wrap;font-size:12px }
.incident button { margin-left:auto }
.incident b,.stats .danger,.danger { color:var(--danger) }
.live .warning,.warning { color:#865409 }
.ok { color:#12776d }
.live summary { color:var(--navy);cursor:pointer;font-size:12px;font-weight:580 }
.live details[open] summary { margin-bottom:6px }
.nodes { max-height:190px;overflow:auto;font-size:12px;scrollbar-width:thin }
.nodes > div { padding:4px 0 }
.nodes > div > span:first-child { flex:1 }
.nodes > div > :not(:first-child) { flex:none }
.rules { border:1px solid var(--line);border-radius:11px }
.rule { display:grid;grid-template-columns:minmax(0,1fr);gap:5px;padding:12px 14px }
.rule + .rule { border-top:1px solid var(--subline) }
.rule-head > div:first-child { display:flex;align-items:baseline;gap:7px;flex-wrap:wrap }
.rule-head b { font:600 14px/1.5 ui-monospace,SFMono-Regular,Consolas,monospace }
.rule-note { color:#465b7b }
.method,.config-tag { color:var(--blue);background:var(--soft);border-radius:6px;padding:2px 7px;align-self:start }
.actions { flex:none;gap:2px }
.net-rail section { display:grid;gap:6px }
.net-rail section + section { border-top:1px solid var(--line);padding-top:15px }
.net-rail h3 { margin-bottom:3px }
.net-rail > * { min-width:0 }
.copy { margin-right:auto }
@media(max-width:560px) {
  .live { padding:12px }
  .stats { grid-template-columns:repeat(2,minmax(0,1fr));gap:10px }
  .stats b { font-size:18px }
  .rule { padding:10px }
  .net-foot { gap:6px }
  .net-foot .btn { padding-inline:9px }
  .nodes > div { flex-wrap:wrap }
}
</style>
