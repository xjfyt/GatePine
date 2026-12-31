<script setup lang="ts">
import { computed, ref } from 'vue'
import { ArrowUpRight } from 'lucide-vue-next'
import type { GatewayMetrics } from '../../types'
import { compact, count, percent } from './display'

const props = defineProps<{ metrics: GatewayMetrics }>()
defineEmits<{ logs: [] }>()
const focused = ref<number | null>(null)
const segments = computed(() => {
  const { statusCodes: codes, requests, errors } = props.metrics
  const rows = codes ? [
    { name: '2xx', color: '#2c69ef', value: codes.success },
    { name: '3xx', color: '#72c5fb', value: codes.redirect },
    { name: '4xx', color: '#f5a045', value: codes.clientError },
    { name: '5xx', color: '#e35364', value: codes.serverError },
    ...(codes.other ? [{ name: '其他', color: '#8797b8', value: codes.other }] : []),
  ] : [
    { name: '非错误', color: '#2c69ef', value: requests - errors },
    { name: '错误', color: '#e35364', value: errors },
  ]
  let offset = 0
  return rows.map(row => {
    const size = 100 * row.value / (requests || 1)
    const segment = { ...row, offset, size, share: percent(row.value, requests) }
    offset += size
    return segment
  })
})
const selected = computed(() => focused.value == null ? null : segments.value[focused.value])
</script>

<template>
  <section class="panel responses">
    <header><h2>响应状态</h2><span>启动至今</span></header>
    <div class="breakdown" @mouseleave="focused = null">
      <div class="ring" aria-hidden="true">
        <svg viewBox="0 0 120 120">
          <circle cx="60" cy="60" r="50" fill="none" stroke="#edf2fb" stroke-width="14" />
          <template v-for="(row, i) in segments" :key="row.name">
            <circle v-if="row.value" cx="60" cy="60" r="50" fill="none" :stroke="row.color"
                    transform="rotate(-90 60 60)" pathLength="100" :stroke-width="focused === i ? 17 : 14"
                    :stroke-dasharray="row.size + ' 100'" :stroke-dashoffset="-row.offset" @mouseenter="focused = i" />
          </template>
        </svg>
        <div>
          <strong>{{ selected?.share ?? percent(metrics.errors, metrics.requests) }}</strong>
          {{ selected?.name ?? '错误率' }}
        </div>
      </div>
      <div class="legend">
        <div v-for="(row, i) in segments" :key="row.name" :title="count(row.value) + ' 次 · ' + row.share"
             :class="{ current: focused === i }" @mouseenter="focused = i" @focus="focused = i" @blur="focused = null" tabindex="0">
          <i :style="{background:row.color}" />{{ row.name }}
          <b>{{ row.value > 99999 ? compact(row.value) : count(row.value) }}</b>
        </div>
      </div>
    </div>
    <footer>
      <span>错误请求 <b :class="{ danger: metrics.errors }" :title="count(metrics.errors)">{{ compact(metrics.errors) }}</b></span>
      <button @click="$emit('logs')">查看日志<ArrowUpRight :size="14" /></button>
    </footer>
  </section>
</template>

<style scoped>
.responses { padding:20px 20px 16px; min-height:286px; container-type:inline-size; display:flex; flex-direction:column; font-size:12px; color:var(--muted) }
header,footer,.breakdown,.legend > div { display:flex; justify-content:space-between; align-items:center }
h2 { color:var(--text); font-size:15px }
.breakdown { gap:clamp(10px,5cqw,26px); flex:1; padding:15px 0; justify-content:space-evenly }
.ring { position:relative; width:min(52%,175px); flex:none }
svg:not(.lucide) { display:block; width:100% }
circle { transition:stroke-width .16s ease }
.ring div { position:absolute; inset:0; display:grid; justify-items:center; align-content:center; pointer-events:none }
.ring strong { font-size:clamp(15px,6.8cqw,24px); letter-spacing:-.02em; color:var(--text) }
.legend { flex:1; min-width:0; max-width:210px; display:grid; gap:3px }
.legend > div { gap:6px; border-radius:5px; padding:6px 2px; cursor:default }
.legend i { width:8px; height:8px; border-radius:3px; flex:none }
.legend .current { background:var(--hover) }
b { margin-left:auto; font-weight:600; color:var(--text); overflow-wrap:anywhere }
footer { border-top:1px solid var(--subline); padding-top:15px; gap:5px; flex-wrap:wrap }
footer b { margin-left:4px }
footer .danger { color:var(--danger) }
footer button { font-weight:550; gap:3px; color:var(--blue); font-size:12.5px }
footer button:hover { text-decoration:underline; text-underline-offset:3px }
@container overview (max-width:920px) { .responses { padding-inline:15px } }
@container (width < 275px) {
  .ring { width:46% }
  .ring strong { font-size:14px }
  .legend > div { gap:4px }
}
</style>
