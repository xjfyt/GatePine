<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { Cable, Clock3, Cpu, MemoryStick } from 'lucide-vue-next'
import type { GatewayMetrics } from '../../types'
import { bytes, compact, count, percent, precise, uptime } from './display'

const props = defineProps<{ metrics: GatewayMetrics }>()
const selected = ref<number | null>(null)
const times = computed(() => [
  { name: '平均', ms: props.metrics.avgMs },
  { name: 'P50', ms: props.metrics.p50Ms },
  { name: 'P90', ms: props.metrics.p90Ms },
  { name: 'P99', ms: props.metrics.p99Ms },
])
const buckets = computed(() => {
  const data = props.metrics.latencyBuckets ?? []
  const max = Math.max(1, ...data.map(b => b.count))
  return data.map((b, i) => {
    const lower = data[i - 1]?.leMs ?? 0
    const interval = b.leMs == null ? '> ' + lower : !i ? '≤ ' + b.leMs : '(' + lower + ', ' + b.leMs + ']'
    return { height: 100 * b.count / max, range: interval + ' ms', count: b.count }
  })
})
const current = computed(() => selected.value == null ? null : buckets.value[selected.value])
const protocolColors = ['#2964e8', '#66b5f6', '#8168dd', '#415895']
const protocols = computed(() => (props.metrics.protocols ?? []).map((p, i) => ({
  ...p, color: protocolColors[i % protocolColors.length],
  share: percent(p.requests, props.metrics.requests),
  width: 100 * p.requests / (props.metrics.requests || 1),
})))
const processItems = computed(() => {
  const { uptimeSeconds, rssBytes, cpuPercent, connections } = props.metrics
  return [
    { icon: MemoryStick, name: '常驻内存', value: rssBytes ? bytes(rssBytes) : '—', detail: '网关进程当前 RSS' },
    { icon: Cpu, name: 'CPU 使用率', value: cpuPercent == null ? '—' : precise(cpuPercent) + '%', detail: '100% 等于占满一个核心，首次采样或系统不支持时无数据' },
    { icon: Cable, name: '连接占用率', value: connections ? percent(connections.active, connections.limit) : '—', detail: '活跃业务连接数占全局连接上限的比例' },
    { icon: Clock3, name: '运行时长', value: uptime(uptimeSeconds), detail: '进程启动至今 ' + count(uptimeSeconds) + ' 秒' },
  ]
})

// Retain only a short, timestamped history while this page stays open.
const memory = ref<{ time: number; value: number }[]>([])
watch(() => props.metrics, (m, prev) => {
  const now = Date.now()
  if (!m.rssBytes || (prev && prev.uptimeSeconds > m.uptimeSeconds)) memory.value = []
  if (m.rssBytes) memory.value = [...memory.value.filter(p => p.time >= now - 300000), { time:now, value:m.rssBytes }].slice(-64)
}, { immediate:true })
const trend = computed(() => {
  const begin = memory.value[0]?.time ?? 0
  const elapsed = (memory.value.at(-1)?.time ?? 0) - begin
  if (elapsed < 1000) return null
  const peak = Math.max(...memory.value.map(p => p.value))
  const path = memory.value.map(p => (100 * (p.time - begin) / elapsed) + ',' + (100 - 100 * p.value / peak)).join(' ')
  return { path, label: '近 ' + Math.round(elapsed / 1000) + ' 秒 RSS，峰值 ' + bytes(peak) }
})
</script>

<template>
  <section class="panel insight latency">
    <header><h2>耗时分布</h2><span>毫秒 · ms</span></header>
    <div class="times">
      <div v-for="row in times" :key="row.name">
        {{ row.name }}<strong>{{ metrics.requests ? precise(row.ms) : '—' }}</strong>
      </div>
    </div>
    <template v-if="metrics.requests && buckets.length">
      <div class="bars" aria-label="各耗时区间的请求量" @mouseleave="selected = null">
        <div v-for="(b, i) in buckets" :key="i" :class="{ picked:selected === i }" tabindex="0"
             :aria-label="b.range + '，' + count(b.count) + ' 次'" @mouseenter="selected = i" @focus="selected = i" @blur="selected = null">
          <i v-if="b.count" :style="{ height:b.height + '%' }" />
        </div>
      </div>
      <div class="axis">
        <template v-if="current"><span>{{ current.range }}</span><b>{{ count(current.count) }} 次</b></template>
        <template v-else><span>{{ buckets[0]?.range }}</span><span>{{ buckets.at(-1)?.range }}</span></template>
      </div>
    </template>
    <div v-else class="missing">暂无耗时分布样本</div>
  </section>
  <section class="panel insight">
    <header><h2>协议分布</h2><span>按累计请求量</span></header>
    <template v-if="protocols.length">
      <div class="stack" aria-hidden="true">
        <i v-for="p in protocols" :key="p.name" :style="{ width:p.width + '%', background:p.color }" />
      </div>
      <div v-for="p in protocols" :key="p.name" class="protocol" :title="p.name + ' · ' + count(p.requests) + ' 次'">
        <i :style="{ background:p.color }" />{{ p.name }}<b>{{ p.requests > 99999 ? compact(p.requests) : count(p.requests) }}</b>
        <span>{{ p.share }}</span>
      </div>
    </template>
    <div v-else class="missing">暂无协议采样</div>
  </section>
  <section class="panel insight">
    <header><h2>网关进程</h2><span>实时采样</span></header>
    <div v-for="(row, i) in processItems" :key="row.name" class="process" :title="row.detail">
      <component :is="row.icon" :size="16" />{{ row.name }}
      <svg v-if="!i && trend" viewBox="0 0 100 100" preserveAspectRatio="none" :aria-label="trend.label">
        <title>{{ trend.label }}</title>
        <polygon :points="'0,100 ' + trend.path + ' 100,100'" fill="#eff5ff" />
        <polyline :points="trend.path" fill="none" stroke="#4380f0" stroke-width="1.6" vector-effect="non-scaling-stroke" />
      </svg>
      <b>{{ row.value }}</b>
    </div>
  </section>
</template>

<style scoped>
.insight { display:flex; flex-direction:column; min-width:0; min-height:230px; padding:18px 20px 14px; color:var(--muted); font-size:12px; container-type:inline-size }
header,.protocol,.process,.axis { display:flex; justify-content:space-between; align-items:center; gap:9px }
header { margin-bottom:12px }
h2 { font-size:15px; color:var(--text) }
.times { display:grid; grid-template-columns:repeat(4,minmax(0,1fr)); gap:8px; margin:2px 0 14px }
.times strong { display:block; margin-top:3px; color:var(--text); font-size:clamp(14px,5.6cqw,18px); line-height:1.25; letter-spacing:-.02em; overflow-wrap:anywhere }
.bars { display:flex; border-bottom:1px solid var(--line); flex:1; min-height:65px; background:repeating-linear-gradient(to bottom,#edf2fb 0 1px,transparent 1px 50%) }
.bars div { flex:1; display:flex; align-items:end; cursor:crosshair; padding-inline:.45% }
.bars div.picked { background:var(--hover) }
.bars i { width:100%; min-height:2px; border-radius:3px 3px 0 0; background:linear-gradient(#477ef2,#a5c7ff) }
.bars .picked i { background:#2454cf }
.axis { margin-top:7px; font-size:11px }
.missing { display:grid; flex:1; place-items:center; background:var(--hover); border-radius:8px }
.stack { display:flex; background:var(--subline); border-radius:5px; overflow:hidden; height:10px; margin:7px 0 13px }
.protocol,.process { flex:1; justify-content:flex-start; font-size:13px; overflow-wrap:anywhere }
.protocol i { width:8px; height:8px; border-radius:3px; flex:none }
b { font-weight:600; color:var(--text); margin-left:auto }
.protocol span { min-width:72px; text-align:right; font-size:12px }
.process + .process { border-top:1px solid var(--subline) }
.process svg { color:#5573a8 }
.process svg:not(.lucide) { width:23%; height:18px; overflow:visible; margin-left:auto }
.process svg:not(.lucide) + b { margin-left:4px }
@container overview (max-width:850px) {
  .insight { padding-inline:14px }
}
@container (width < 260px) {
  .process,.protocol { gap:6px; font-size:12px }
  .times { gap:3px }
  .process svg:not(.lucide) { display:none }
}
</style>
