<script setup lang="ts">
import { computed, shallowRef, watch } from 'vue'
import { Cable, Clock3, Cpu, MemoryStick } from 'lucide-vue-next'
import type { GatewayMetrics } from '../../types'
import { bytes, count, percent, precise, uptime } from './display'
import { record, trace } from './process'

const props = defineProps<{ metrics: GatewayMetrics }>()
const history = shallowRef<ReturnType<typeof record>>([])
watch(() => props.metrics, (m, prev) => {
  const restart = prev && (m.uptimeSeconds < prev.uptimeSeconds || prev.startedAt !== m.startedAt)
  history.value = record(restart ? [] : history.value, m, performance.now())
}, { immediate:true })

const items = computed(() => {
  const { uptimeSeconds, rssBytes, cpuPercent, connections } = props.metrics
  return [
    { icon:MemoryStick, name:'常驻内存', color:'#3477ef', trend:trace(history.value, 'rss'),
      value:rssBytes ? bytes(rssBytes) : '—', detail:'网关进程当前 RSS' },
    { icon:Cpu, name:'CPU 使用率', color:'#10a199', trend:trace(history.value, 'cpu'),
      value:cpuPercent == null ? '—' : precise(cpuPercent) + '%', detail:'100% 等于占满一个核心，首次采样或系统不支持时无数据' },
    { icon:Cable, name:'连接占用率', color:'#7864da', trend:trace(history.value, 'connections'),
      value:connections ? percent(connections.active, connections.limit) : '—', detail:'活跃业务连接数占全局连接上限的比例' },
    { icon:Clock3, name:'运行时长', value:uptime(uptimeSeconds), detail:'进程启动至今 ' + count(uptimeSeconds) + ' 秒' },
  ].map((row, i) => {
    const t = row.trend
    const hint = t ? ' · 近 ' + t.seconds + ' 秒峰值 ' + (i ? precise(t.peak) + '%' : bytes(t.peak)) : ''
    return { ...row, hint:row.detail + hint }
  })
})
</script>

<template>
  <section class="panel process">
    <header><h2>网关进程</h2><span title="从打开本页起，最多保留近 5 分钟的 64 个采样点">实时采样</span></header>
    <div v-for="row in items" :key="row.name" class="item" :title="row.hint">
      <component :is="row.icon" :size="16" />{{ row.name }}
      <svg v-if="row.trend" viewBox="0 0 100 100" preserveAspectRatio="none" :aria-label="row.hint" :style="{color:row.color}">
        <polygon :points="'0,100 ' + row.trend.points + ' 100,100'" fill="currentColor" fill-opacity=".07" />
        <polyline :points="row.trend.points" fill="none" stroke="currentColor" stroke-width="1.6" vector-effect="non-scaling-stroke" />
      </svg>
      <b>{{ row.value }}</b>
    </div>
  </section>
</template>

<style scoped>
.process { display:flex; flex-direction:column; min-width:0; min-height:230px; padding:18px 20px 14px; color:var(--muted); font-size:12px; container-type:inline-size }
header,.item { display:flex; align-items:center; gap:9px }
header { justify-content:space-between; margin-bottom:8px }
h2 { font-size:15px; color:var(--text) }
.item { flex:1; min-height:36px; font-size:13px; overflow-wrap:anywhere }
.item + .item { border-top:1px solid var(--subline) }
.item svg { color:#6680a6 }
.item svg:not(.lucide) { min-width:0; width:23%; height:19px; overflow:visible; margin-left:auto }
b { font-weight:600; color:var(--text); margin-left:auto }
.item svg:not(.lucide) + b { margin-left:4px; min-width:26%; text-align:right }
@container overview (max-width:850px) { .process { padding-inline:14px } }
@container (width < 260px) {
  .item { gap:6px; font-size:12px }
  .item svg:not(.lucide) { display:none }
  .item svg:not(.lucide) + b { margin-left:auto }
}
</style>
