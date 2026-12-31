<script setup lang="ts">
import { computed, ref } from 'vue'
import type { GatewayMetrics } from '../../types'
import { compact, count, percent, precise } from './display'

const props = defineProps<{ metrics: GatewayMetrics; sessionOnly?:boolean }>()
const selected = ref<number | null>(null)
const latency = computed(() => props.metrics.http ?? props.metrics)
const samples = computed(() => props.metrics.http?.samples ?? props.metrics.requests)
const times = computed(() => [
  { name: '平均', ms: latency.value.avgMs },
  { name: 'P50', ms: latency.value.p50Ms },
  { name: 'P90', ms: latency.value.p90Ms },
  { name: 'P99', ms: latency.value.p99Ms },
].map(row => ({
  ...row,
  value: !samples.value || row.ms == null ? '—' : row.ms >= 1e6 ? compact(row.ms) : precise(row.ms),
})))
// Reserve space for the whole number. Four long labels are easier
// to compare in a two-by-two layout than when split at a digit.
const twoRows = computed(() => times.value.reduce((n, t) => n + Math.max(3, t.value.length), 0) > 24)
const buckets = computed(() => {
  const data = latency.value.latencyBuckets ?? []
  const max = Math.max(1, ...data.map(b => b.count))
  return data.map((b, i) => {
    const lower = data[i - 1]?.leMs ?? 0
    const interval = b.leMs == null ? '> ' + lower : !i ? '≤ ' + b.leMs : '(' + lower + ', ' + b.leMs + ']'
    return { height: 100 * b.count / max, range: interval + ' ms', count: b.count }
  })
})
const busiest = computed(() => buckets.value.reduce((peak,b,i) => b.count > buckets.value[peak].count ? i : peak, 0))
const current = computed(() => buckets.value[selected.value ?? busiest.value])
function select(index:number) {
  selected.value = Math.min(buckets.value.length - 1, Math.max(0, index))
}
const protocolColors = ['#3477ef', '#40b2c8', '#8a7ae4', '#405880']
const protocols = computed(() => (props.metrics.protocols ?? []).filter(p => p.requests).map((p, i) => ({
  ...p, color: protocolColors[i % protocolColors.length],
  share: percent(p.requests, props.metrics.requests),
  width: 100 * p.requests / (props.metrics.requests || 1),
})))
</script>

<template>
  <section v-if="!sessionOnly" class="panel insight latency">
    <header>
      <h2>{{ metrics.http ? 'HTTP 耗时分布' : '耗时分布' }}</h2>
      <span :title="'启动至今 ' + count(samples) + ' 个完成样本'">{{ compact(samples) }} 次 · ms</span>
    </header>
    <div class="times" :class="{ 'two-rows': twoRows }">
      <div v-for="row in times" :key="row.name">
        {{ row.name }}<strong :title="samples && row.ms != null ? precise(row.ms) + ' ms' : undefined">{{ row.value }}</strong>
      </div>
    </div>
    <template v-if="samples && buckets.length">
      <div class="bars" role="slider" tabindex="0" aria-label="各耗时区间的请求量"
           :aria-valuemin="0" :aria-valuemax="buckets.length - 1" :aria-valuenow="selected ?? busiest"
           :aria-valuetext="current.range + '，' + count(current.count) + ' 次'"
           @mouseleave="selected = null" @blur="selected = null" @focus="selected ??= busiest"
           @keydown.left.prevent="select((selected ?? busiest) - 1)" @keydown.right.prevent="select((selected ?? busiest) + 1)"
           @keydown.home.prevent="select(0)" @keydown.end.prevent="select(buckets.length - 1)" @keydown.esc="selected = null">
        <div v-for="(b, i) in buckets" :key="i" :class="{ picked:selected === i }"
             @mouseenter="selected = i" @click="selected = i">
          <i v-if="b.count" :style="{ height:b.height + '%' }" />
        </div>
      </div>
      <div class="axis">
        <span>{{ selected !== null ? '所选区间' : '最集中' }} &nbsp;{{ current.range }}</span>
        <b>{{ count(current.count) }} 次</b>
      </div>
    </template>
    <div v-else class="missing">{{ metrics.http ? '暂无 HTTP 耗时样本' : '暂无耗时分布样本' }}</div>
  </section>
  <section class="panel insight" :class="{compact:protocols.length<=1}">
    <header><h2>协议分布</h2><span>按累计请求量</span></header>
    <template v-if="protocols.length">
      <div v-for="p in protocols" :key="p.name" class="protocol" :title="p.name + ' · ' + count(p.requests) + ' 次'">
        <strong>{{ p.name }}</strong>
        <div class="track" aria-hidden="true"><i :style="{ width:p.width + '%', background:p.color }" /></div>
        <b>{{ p.requests > 99999 ? compact(p.requests) : count(p.requests) }}</b>
        <span>{{ p.share }}</span>
      </div>
    </template>
    <div v-else class="missing">暂无协议采样</div>
  </section>
</template>

<style scoped>
.insight { display:flex; flex-direction:column; min-width:0; min-height:230px; padding:18px 20px 14px; color:var(--muted); font-size:12px; container-type:inline-size }
header,.protocol,.axis { display:flex; justify-content:space-between; align-items:center; gap:9px }
header { margin-bottom:12px; flex-wrap:wrap }
h2 { font-size:15px; color:var(--text) }
.times { display:grid; grid-template-columns:repeat(4,minmax(max-content,1fr)); gap:8px; margin:2px 0 14px }
.times.two-rows { grid-template-columns:repeat(2,minmax(max-content,1fr)) }
.times strong { display:block; margin-top:3px; color:var(--text); font-size:clamp(14px,5.6cqw,18px); line-height:1.25; letter-spacing:-.02em; white-space:nowrap; font-variant-numeric:tabular-nums }
.bars { display:flex; border-bottom:1px solid var(--line); flex:1; min-height:65px; background:repeating-linear-gradient(to bottom,#edf2fb 0 1px,transparent 1px 50%) }
.bars div { flex:1; display:flex; align-items:end; cursor:crosshair; padding-inline:.45% }
.bars div.picked { background:var(--hover) }
.bars i { width:100%; min-height:2px; border-radius:3px 3px 0 0; background:linear-gradient(#77b6ff,#3778f0) }
.bars .picked i { background:#2454cf }
.axis { margin-top:9px; font-size:11.5px; flex-wrap:wrap }
.missing { display:grid; flex:1; place-items:center; background:var(--hover); border-radius:8px }
.protocol { flex:1; display:grid; grid-template-columns:42px minmax(12px,1fr) 72px 66px; font-size:12.5px; overflow-wrap:anywhere }
.protocol strong { font-weight:550; color:var(--text) }
.track { height:7px; background:#eef3fa; border-radius:5px; overflow:hidden }
.track i { display:block; height:100%; border-radius:5px; transition:width .25s ease }
b { font-weight:600; color:var(--text); margin-left:auto }
.protocol span { text-align:right; font-size:12px }
@container overview (max-width:850px) { .insight { padding-inline:14px } }
@container overview (max-width:550px) {
  .insight.compact { min-height:0; padding-block:14px }
  .compact header { margin-bottom:9px }
  .compact .missing { min-height:44px }
}
@container (width < 260px) {
  .protocol { gap:5px; font-size:12px; grid-template-columns:36px minmax(6px,1fr) 51px 60px }
  .times { gap:3px }
}
</style>
