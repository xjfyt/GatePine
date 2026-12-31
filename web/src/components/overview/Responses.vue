<script setup lang="ts">
import { computed, ref, useId } from 'vue'
import { ArrowUpRight, ChevronRight } from 'lucide-vue-next'
import type { GatewayMetrics } from '../../types'
import { compact, count, percent } from './display'

const props = defineProps<{ metrics: GatewayMetrics }>()
defineEmits<{ logs: [family:string] }>()
const focused = ref<number | null>(null)
const id = useId()
const segments = computed(() => {
  const { statusCodes: codes, requests, errors } = props.metrics
  const rows = codes ? [
    { name: '2xx', filter:'2', color: '#2c69ef', value: codes.success },
    { name: '3xx', filter:'3', color: '#55c6db', value: codes.redirect },
    { name: '4xx', filter:'4', color: '#ef993e', value: codes.clientError },
    { name: '5xx', filter:'5', color: '#e35364', value: codes.serverError },
    ...(codes.other ? [{ name: '其他', filter:'', color: '#8797b8', value: codes.other }] : []),
  ] : [
    { name: '非错误', filter:'', color: '#2c69ef', value: requests - errors },
    { name: '错误', filter:'error', color: '#e35364', value: errors },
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
    <header><h2 title="TCP、TLS 透传与 UDP 按网关内部完成状态分组，gRPC 业务失败也会计入错误率">响应状态</h2><span>启动至今</span></header>
    <div class="breakdown" @mouseleave="focused = null">
      <div class="ring" aria-hidden="true">
        <svg viewBox="0 0 120 120">
          <defs>
            <linearGradient :id="id" x1="0" y1="0" x2="1" y2=".9">
              <stop stop-color="#215ae0"/><stop offset="1" stop-color="#519aff"/>
            </linearGradient>
          </defs>
          <circle cx="60" cy="60" r="50" fill="none" stroke="#edf2fb" stroke-width="12" />
          <template v-for="(row, i) in segments" :key="row.name">
            <circle v-if="row.value" cx="60" cy="60" r="50" fill="none"
                    :stroke="i ? row.color : 'url(#' + id + ')'" transform="rotate(-90 60 60)" pathLength="100"
                    :stroke-width="focused === i ? 15 : 12" :opacity="selected && focused !== i ? .35 : 1"
                    :stroke-dasharray="row.size + ' 100'" :stroke-dashoffset="-row.offset" @mouseenter="focused = i" />
          </template>
        </svg>
        <div>
          <strong>{{ selected?.share ?? percent(metrics.errors, metrics.requests) }}</strong>
          {{ selected?.name ?? '错误率' }}
        </div>
      </div>
      <div class="legend">
        <button v-for="(row, i) in segments" :key="row.name" :disabled="!row.filter"
                :title="count(row.value) + ' 次 · ' + row.share + (row.filter ? ' · 查看最近日志' : '')"
                :aria-label="row.name + '，' + count(row.value) + ' 次，' + row.share + (row.filter ? '，查看最近日志' : '')"
                :class="{ current: focused === i }" @mouseenter="focused = i" @focus="focused = i"
                @blur="focused = null" @click="$emit('logs', row.filter)">
          <i :style="{background:row.color}" />{{ row.name }}
          <b>{{ row.value > 99999 ? compact(row.value) : count(row.value) }}</b>
          <ChevronRight v-if="row.filter" :size="13" />
        </button>
      </div>
    </div>
    <small v-if="metrics.grpc?.errors">错误率包含 gRPC 失败，分组保留网关状态。</small>
    <footer>
      <button :class="{ danger: metrics.errors }" :title="count(metrics.errors) + ' 次错误 · 查看最近错误日志'"
              @click="$emit('logs', 'error')">错误请求 <b>{{ count(metrics.errors) }}</b></button>
      <button @click="$emit('logs','all')">查看日志<ArrowUpRight :size="14" /></button>
    </footer>
  </section>
</template>

<style scoped>
small { font-size:11.5px; margin-bottom:10px }
.responses { padding:20px 20px 16px; min-height:286px; container-type:inline-size; display:flex; flex-direction:column; font-size:12px; color:var(--muted) }
header,footer,.breakdown,.legend button { display:flex; justify-content:space-between; align-items:center }
h2 { color:var(--text); font-size:15px }
.breakdown { gap:clamp(8px,4cqw,22px); flex:1; padding:15px 0; justify-content:space-evenly }
.ring { position:relative; width:min(52%,178px); flex:none }
svg:not(.lucide) { display:block; width:100% }
circle { transition:stroke-width .16s ease,opacity .16s ease }
.ring div { position:absolute; inset:0; display:grid; justify-items:center; align-content:center; pointer-events:none }
.ring strong { font-size:clamp(16px,6.6cqw,25px); letter-spacing:-.025em; line-height:1.4; color:var(--text) }
.legend { flex:1; min-width:0; max-width:210px; display:grid; gap:3px }
.legend button { gap:6px; border-radius:7px; padding:7px 4px 7px 7px; font-size:12.5px }
.legend button:disabled { cursor:default; opacity:1; padding-right:23px }
.legend svg { color:#b2c0d7; transition:transform .15s ease }
.legend .current svg { color:var(--blue); transform:translateX(2px) }
.legend i { width:8px; height:8px; border-radius:3px; flex:none }
.legend .current { background:var(--hover); color:var(--blue) }
b { margin-left:auto; font-weight:600; color:var(--text); overflow-wrap:anywhere }
footer { border-top:1px solid var(--subline); padding-top:15px; gap:5px; flex-wrap:wrap }
footer b { margin-left:4px }
footer .danger b { color:var(--danger) }
footer button:last-child { font-weight:550; gap:3px; color:var(--blue); font-size:12.5px }
footer button:hover { text-decoration:underline; text-underline-offset:3px }
@container overview (max-width:920px) { .responses { padding-inline:15px } }
@container (width < 300px) {
  .ring { width:46% }
  .ring strong { font-size:14px }
  .legend button { gap:4px; padding-inline:5px 2px }
}
</style>
