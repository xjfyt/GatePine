<script setup lang="ts">
import { computed, useId } from 'vue'
import { ArrowDownLeft, ArrowUpRight, Cable, ChartNoAxesCombined, MoveVertical, Timer } from 'lucide-vue-next'
import type { GatewayMetrics } from '../../types'
import { bytes, compact, count, curves, percent, precise } from './display'

const props = defineProps<{ metrics: GatewayMetrics; series: GatewayMetrics['series'] }>()
const id = useId()
const cards = computed(() => {
  const m = props.metrics
  const points = props.series.slice(-30)
  const [value, unit] = bytes(m.bytesIn + m.bytesOut).split(' ')
  const active = m.connections?.active ?? m.active
  return [
    {
      label: '累计请求', icon: ChartNoAxesCombined, color: '#fff',
      value: m.requests >= 1e6 ? compact(m.requests) : count(m.requests),
      detail: '启动至今共 ' + count(m.requests) + ' 次请求',
      samples: points.map(p => p.requests),
    },
    {
      label: '累计流量', icon: MoveVertical, color: '#2477da', value, unit,
      detail: '入站 ' + count(m.bytesIn) + ' B，出站 ' + count(m.bytesOut) + ' B',
      samples: points.map(p => p.bytesIn + p.bytesOut),
    },
    {
      label: 'P95 延迟', icon: Timer, color: '#775adb',
      value: m.requests ? precise(m.p95Ms) : '—', unit: 'ms',
      detail: '根据启动至今的耗时直方图估算',
      samples: points.map(p => p.requests ? p.p95Ms ?? null : null),
    },
    {
      label: m.connections ? '活跃连接' : '当前活跃', icon: Cable, color: '#2359ce',
      value: active >= 1e6 ? compact(active) : count(active),
      detail: m.connections ? '业务连接 ' + count(active) + '，上限 ' + count(m.connections.limit) : '正在处理的请求与连接',
      samples: [],
    },
  ].map(card => {
    const peak = Math.max(...card.samples.map(n => n ?? 0), 0)
    return { ...card, paths: peak ? curves(card.samples, peak) : [] }
  })
})
</script>

<template>
  <section class="summary" aria-label="运行指标">
    <article v-for="(card, i) in cards" :key="card.label" class="panel metric" :style="{ '--series': card.color }">
      <header><span><component :is="card.icon" :size="16" /></span>{{ card.label }}</header>
      <div class="measure" :title="card.detail">
        <strong>{{ card.value }} <small v-if="card.unit">{{ card.unit }}</small></strong>
        <div v-if="card.paths.length" class="spark" :title="'最近 ' + Math.min(series.length, 30) + ' 个自然分钟的采样'">
          <svg viewBox="0 0 100 100" preserveAspectRatio="none" aria-hidden="true">
            <defs>
              <linearGradient :id="id+i" x1="0" y1="0" x2="0" y2="1">
                <stop offset="0" stop-color="currentColor" stop-opacity=".28" />
                <stop offset="1" stop-color="currentColor" stop-opacity=".015" />
              </linearGradient>
            </defs>
            <g v-for="(segment, j) in card.paths" :key="j">
              <path :d="segment.area" :fill="'url(#' + id + i + ')'" />
              <path :d="segment.line" fill="none" stroke="currentColor" stroke-width="1.6" vector-effect="non-scaling-stroke" />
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
        <span><ArrowDownLeft :size="13" />{{ bytes(metrics.bytesIn) }}</span>
        <span><ArrowUpRight :size="13" />{{ bytes(metrics.bytesOut) }}</span>
      </footer>
      <footer v-else-if="i === 2">P99 <em />{{ metrics.requests ? precise(metrics.p99Ms) + ' ms' : '暂无样本' }}</footer>
      <footer v-else>
        <template v-if="metrics.connections"><span>上限 {{ count(metrics.connections.limit) }}</span><em /></template>
        <span>处理中 {{ count(metrics.active) }}</span>
      </footer>
    </article>
  </section>
</template>

<style scoped>
.summary { display:grid; gap:var(--gap); grid-template-columns:repeat(4,minmax(0,1fr)) }
.metric { min-width:0; padding:16px 18px; container-type:inline-size }
.metric:first-child { color:white; background:radial-gradient(ellipse at 100% 0,#559dff77,transparent 75%),linear-gradient(117deg,#1e50c2,#2f74ec); border-color:#2562d7; box-shadow:0 4px 12px #1a52d11c }
header,.measure,footer,footer span { display:flex; align-items:center }
header { color:#4c607e; font-size:13px; font-weight:550; gap:9px }
header span { width:27px; height:27px; display:grid; place-items:center; background:color-mix(in srgb,var(--series) 9%,white); color:var(--series); border-radius:8px }
.metric:first-child header span { background:#ffffff2b }
.metric:first-child header,.metric:first-child footer { color:#f1f7ff }
.measure { justify-content:space-between; gap:14px; margin:10px 0 8px }
strong { font-size:clamp(23px,2.7vw,30px); letter-spacing:-.035em; line-height:1.18; overflow-wrap:anywhere }
small { font-size:14px; color:var(--muted); font-weight:500; letter-spacing:0 }
.spark,.load { position:relative; color:var(--series); width:37%; min-width:0; height:29px }
.spark svg { display:block; width:100%; height:100%; overflow:visible }
.spark i { position:absolute; width:6px; height:6px; box-shadow:0 0 0 4px color-mix(in srgb,currentColor 13%,transparent); border-radius:50%; background:currentColor; transform:translate(-50%,-50%) }
.load { height:24px; background:#e3ebfa; mask:repeating-linear-gradient(90deg,black 0 calc(5% - 2px),transparent 0 5%) }
.load i { display:block; height:100%; background:linear-gradient(90deg,#72aeff,#2359ce) }
footer { font-size:12px; color:var(--muted); gap:4px 8px; flex-wrap:wrap }
footer span { gap:2px }
footer svg { color:var(--series) }
footer em { width:3px; height:3px; background:currentColor; opacity:.55; border-radius:50% }
@container overview (max-width:915px) { .metric { padding-inline:12px } }
@container overview (max-width:699px) { .summary { grid-template-columns:repeat(2,minmax(0,1fr)) } }
@container overview (max-width:500px) { .metric { padding:12px } }
@container (width < 190px) {
  strong { font-size:23px }
  small { font-size:12px }
  .measure { gap:6px }
  footer { font-size:11px; gap:3px 5px }
}
@container (width < 155px) {
  header { font-size:12px; gap:5px }
  .spark,.load { display:none }
  strong { font-size:20px }
  footer em { display:none }
  footer { column-gap:8px }
}
</style>
