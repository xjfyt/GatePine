<script setup lang="ts">
import { computed, useId } from 'vue'
import { ArrowDownLeft, ArrowUpRight, Cable, ChartNoAxesCombined, MoveVertical, Timer } from 'lucide-vue-next'
import type { GatewayMetrics } from '../../types'
import { bytes, compact, count, curves, minuteLatency, percent, precise, tileLatency, type TrendKind } from './display'

const props = defineProps<{ metrics: GatewayMetrics; series: GatewayMetrics['series']; interactive:boolean }>()
const kind = defineModel<TrendKind>({ required:true })
const targets:TrendKind[] = ['请求量','流量','延迟']
const id = useId()
const samples = computed(() => props.metrics.http?.samples ?? props.metrics.requests)
const p99 = computed(() => tileLatency((props.metrics.http ?? props.metrics).p99Ms, samples.value))
const cards = computed(() => {
  const m = props.metrics
  const points = props.series.slice(-30)
  const p95 = tileLatency((m.http ?? m).p95Ms, samples.value)
  const [value, unit] = bytes(m.bytesIn + m.bytesOut).split(' ')
  const active = m.connections?.active ?? m.active
  return [
    {
      label: '累计请求', icon: ChartNoAxesCombined, color: '#2868ef',
      value: m.requests >= 1e6 ? compact(m.requests) : count(m.requests),
      detail: '启动至今共 ' + count(m.requests) + ' 次请求',
      samples: points.map(p => p.requests),
    },
    {
      label: '累计流量', icon: MoveVertical, color: '#128ca9', value, unit,
      detail: '入站 ' + count(m.bytesIn) + ' B，出站 ' + count(m.bytesOut) + ' B',
      samples: points.map(p => p.bytesIn + p.bytesOut),
    },
    {
      label: m.http ? 'HTTP P95' : 'P95 延迟', icon: Timer, color: '#775adb',
      value: p95.value, unit: p95.unit,
      detail: m.http ? '启动至今 ' + count(samples.value) + ' 个 HTTP 完成样本，含 gRPC 和 WebSocket 握手' : '根据启动至今的耗时直方图估算',
      samples: points.map(p => minuteLatency(p, !!m.http)),
    },
    {
      label: m.connections ? '活跃连接' : '当前活跃', icon: Cable, color: '#2673c4',
      value: active >= 1e6 ? compact(active) : count(active),
      detail: m.connections ? '业务连接 ' + count(active) + '，上限 ' + count(m.connections.limit) : '正在处理的请求与连接',
      samples: [],
    },
  ].map((card,i) => {
    const peak = Math.max(...card.samples.map(n => n ?? 0), 0)
    return { ...card, target:props.interactive ? targets[i] : undefined, paths: peak && card.samples.length > 1 ? curves(card.samples, peak) : [] }
  })
})
</script>

<template>
  <section class="panel summary" aria-label="运行指标">
    <article v-for="(card, i) in cards" :key="card.label" class="metric" :class="{ chosen:card.target === kind }" :style="{ '--series': card.color }">
      <header>
        <span><component :is="card.icon" :size="16" /></span>
        <button v-if="card.target" :aria-pressed="card.target === kind" :aria-label="'查看' + card.target + '趋势'"
                :title="'查看' + card.target + '趋势 · ' + card.detail" @click="kind = card.target">{{ card.label }}</button>
        <template v-else>{{ card.label }}</template>
      </header>
      <div class="measure" :title="card.detail">
        <strong>{{ card.value }} <small v-if="card.unit">{{ card.unit }}</small></strong>
        <div v-if="card.paths.length" class="spark" :title="'最近 ' + Math.min(series.length, 30) + ' 个自然分钟的采样'">
          <svg viewBox="0 0 100 100" preserveAspectRatio="none" aria-hidden="true">
            <defs>
              <linearGradient :id="id+i" x1="0" y1="0" x2="0" y2="1">
                <stop offset="0" stop-color="currentColor" stop-opacity=".22" />
                <stop offset="1" stop-color="currentColor" stop-opacity=".015" />
              </linearGradient>
            </defs>
            <g v-for="(segment, j) in card.paths" :key="j">
              <path :d="segment.area" :fill="'url(#' + id + i + ')'" />
              <path :d="segment.line" fill="none" stroke="currentColor" stroke-width="1.9" vector-effect="non-scaling-stroke" />
            </g>
          </svg>
          <template v-for="(segment, j) in card.paths" :key="j">
            <i v-if="segment.dot" :style="segment.dot" />
          </template>
        </div>
        <div v-if="i === 3 && metrics.connections?.limit" class="load" :title="'连接占用 ' + percent(metrics.connections.active, metrics.connections.limit)">
          <i :style="{width: Math.min(100, metrics.connections.active / metrics.connections.limit * 100) + '%'}" />
        </div>
      </div>
      <footer v-if="i === 0" title="上一完整分钟的平均每秒请求数，尚无完整分钟时按已运行时间计算">
        <span>{{ metrics.rps == null ? '启动至今' : precise(metrics.rps) + ' RPS' }}</span>
        <em /><span :title="count(metrics.errors) + ' 次错误'">错误 {{ compact(metrics.errors) }}</span>
      </footer>
      <footer v-else-if="i === 1">
        <span title="入站"><ArrowDownLeft :size="13" />{{ bytes(metrics.bytesIn) }}</span>
        <span title="出站"><ArrowUpRight :size="13" />{{ bytes(metrics.bytesOut) }}</span>
      </footer>
      <footer v-else-if="i === 2">P99 <em /><span :title="samples ? precise((metrics.http ?? metrics).p99Ms) + ' ms' : undefined">{{ samples ? p99.value + ' ' + p99.unit : '暂无样本' }}</span></footer>
      <footer v-else>
        <template v-if="metrics.connections"><span>上限 {{ count(metrics.connections.limit) }}</span><em /></template>
        <span>处理中 {{ count(metrics.active) }}</span>
      </footer>
    </article>
    <slot />
  </section>
</template>

<style scoped>
.summary { display:grid; grid-template-columns:repeat(4,minmax(0,1fr)); overflow:hidden }
.metric { position:relative; min-width:0; padding:19px clamp(16px,2cqw,28px); container-type:inline-size; isolation:isolate }
.metric + .metric::before { content:''; position:absolute; inset:20px auto 20px 0; border-left:1px solid var(--subline) }
.chosen { background:linear-gradient(107deg,color-mix(in srgb,var(--series) 6%,white),white 105%) }
.chosen::after { content:''; position:absolute; bottom:0; left:0; right:0; height:2px; background:linear-gradient(90deg,var(--series),color-mix(in srgb,var(--series) 45%,white)) }
header,.measure,footer,footer span { display:flex; align-items:center }
header { color:#465873; font-size:13px; font-weight:550; gap:8px }
header span { width:26px; height:26px; display:grid; place-items:center; background:color-mix(in srgb,var(--series) 8%,white); color:var(--series); border-radius:8px }
.chosen header span { background:var(--series); color:white; box-shadow:0 2px 5px color-mix(in srgb,var(--series) 22%,transparent),inset 0 1px 0 #ffffff66 }
header button::after { content:''; position:absolute; inset:0; z-index:1; transition:background .2s }
header button:hover::after { background:color-mix(in srgb,var(--series) 3%,transparent) }
header button:hover,.chosen header { color:color-mix(in srgb,var(--series) 80%,#102452) }
header button:focus-visible { outline:none }
header button:focus-visible::after { outline:2px solid var(--series); outline-offset:-3px; border-radius:10px }
.measure { justify-content:space-between; gap:12px; margin:9px 0 7px }
strong { font-size:clamp(18px,13cqw,32px); letter-spacing:-.04em; white-space:nowrap; line-height:1.15; font-weight:630 }
small { font-size:clamp(11px,6cqw,14px); color:var(--muted); font-weight:500; letter-spacing:0 }
.spark,.load { position:relative; color:var(--series); width:37%; min-width:0; height:30px }
.spark svg { display:block; width:100%; height:100%; overflow:visible }
.spark i { position:absolute; width:6px; height:6px; box-shadow:0 0 0 4px color-mix(in srgb,currentColor 13%,transparent); border-radius:50%; background:currentColor; transform:translate(-50%,-50%) }
.load { height:22px; background:#e5edfb; mask:repeating-linear-gradient(90deg,black 0 calc(6.25% - 2px),transparent 0 6.25%) }
.load i { display:block; height:100%; background:linear-gradient(90deg,#5797ed,#2359ce); transition:width .25s }
footer { position:relative; z-index:2; font-size:12px; color:var(--muted); gap:4px 8px; flex-wrap:wrap; width:fit-content }
footer span { gap:2px }
footer svg { color:var(--series) }
footer em { width:3px; height:3px; background:currentColor; opacity:.55; border-radius:50% }
@container overview (max-width:915px) { .metric { padding:16px } }
@container overview (max-width:740px) {
  .summary { grid-template-columns:repeat(2,minmax(0,1fr)) }
  .metric:nth-child(odd)::before { display:none }
  .metric:nth-child(n+3) { border-top:1px solid var(--subline) }
}
@container overview (max-width:500px) { .metric { padding:12px } }
@container (width < 190px) {
  .measure { gap:6px }
  footer { font-size:11px; gap:3px 5px }
}
@container (width < 155px) {
  header { font-size:12px; gap:5px }
  .spark,.load { display:none }
  footer em { display:none }
  footer { column-gap:6px }
}
</style>
