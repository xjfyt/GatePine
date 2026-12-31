<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { ChevronLeft, ChevronRight, Gauge, Search } from 'lucide-vue-next'
import type { GatewayMetrics } from '../../types'
import { count, percent, precise } from './display'
import { byPressure, callerRows, gauges, serviceRows, utilization } from './limits'
import type { LogScope } from './logFilter'

const props = defineProps<{metrics:GatewayMetrics}>()
const emit = defineEmits<{logs:[scope:LogScope]}>()
const services = computed(() => serviceRows(props.metrics.serviceLimits ?? []))
const callers = computed(() => callerRows(props.metrics.consumers ?? []))
const selected = ref<'services'|'callers'>('services')
const isService = computed(() => !callers.value.length || !!services.value.length && selected.value === 'services')
const rows = computed(() => isService.value ? services.value : callers.value)
const query = ref('')
const result = computed(() => byPressure(rows.value, query.value))
const page = ref(0)
const size = 5
const pages = computed(() => Math.max(1,Math.ceil(result.value.length / size)))
const visible = computed(() => result.value.slice(page.value * size, (page.value + 1) * size))
watch(isService, () => { query.value = ''; page.value = 0 })
watch(query, () => { page.value = 0 })
watch(pages, n => { page.value = Math.min(page.value,n-1) })

function timeoutLabel(ms?:number) {
  if (!ms) return '关闭'
  return ms % 1000 === 0 ? precise(ms/1000) + ' s' : count(ms) + ' ms'
}
</script>

<template>
  <section v-if="rows.length" class="panel limits" aria-label="流量保护">
    <header>
      <h2><Gauge :size="17"/>流量保护</h2>
      <div v-if="services.length && callers.length" class="tabs" role="group" aria-label="保护维度">
        <button :aria-pressed="isService" @click="selected='services'">服务并发</button>
        <button :aria-pressed="!isService" @click="selected='callers'">调用方额度</button>
      </div>
      <span v-else class="muted">{{ isService ? '服务并发' : '调用方额度' }}</span>
      <label v-if="query || rows.length > size">
        <Search :size="14"/>
        <input type="search" v-model="query" :aria-label="isService ? '搜索受限服务' : '搜索调用方或策略'"
               :placeholder="isService ? '搜索服务' : '搜索调用方或策略'">
      </label>
    </header>
    <table v-if="visible.length" :class="{services:isService}" :aria-label="isService ? '服务并发限制' : '调用方限额使用情况'">
      <thead><tr>
        <th>{{ isService ? '服务' : '调用方 · 所属策略' }}</th>
        <th class="usage">{{ isService ? '在途请求 / 并发上限' : '当前占用 / 上限' }}</th>
        <th>{{ isService ? '响应体空闲上限' : '累计放行' }}</th>
        <th>累计拒绝</th>
        <th v-if="isService">累计空闲超时</th>
      </tr></thead>
      <tbody>
        <tr v-for="row in visible" :key="JSON.stringify([row.policy,row.id])">
          <td class="identity">
            <b :title="row.id">{{ row.id }}</b>
            <small v-if="row.policy" :title="row.policy">策略 {{ row.policy }}</small>
          </td>
          <td class="usage" :data-label="isService ? '在途' : undefined">
            <div v-for="gauge in gauges(row)" :key="gauge.name" :class="{full:utilization(gauge)>=1}">
              <em v-if="gauge.name">{{ gauge.name }}</em>
              <span>{{ count(gauge.used) }} <em>/ {{ gauge.limit ? count(gauge.limit) : '不限' }}</em></span>
              <div v-if="gauge.limit" class="track" :title="percent(gauge.used,gauge.limit)">
                <i :style="{width:Math.min(utilization(gauge),1)*100+'%'}"/>
              </div>
            </div>
          </td>
          <td :data-label="isService ? '空闲上限' : '累计放行'">
            {{ isService ? timeoutLabel(row.idleMs) : count(row.requests ?? 0) }}
            <small v-if="row.caller?.lateUsage" title="已过本次准入窗口后才收到的用量报告次数">迟报 {{ count(row.caller.lateUsage) }}</small>
          </td>
          <td data-label="累计拒绝" :class="{danger:row.rejected}">
            <button v-if="isService && row.rejected" :aria-label="'查看 '+row.id+' 的并发拒绝日志'"
                    title="在最近 100 条日志中查询并发拒绝" @click="emit('logs',{service:row.id,reason:'service_busy'})">{{ count(row.rejected) }}</button>
            <span v-else>{{ count(row.rejected) }}</span>
            <small v-if="row.caller?.concurrencyRejected">并发 {{ count(row.caller.concurrencyRejected) }}</small>
            <small v-if="row.caller?.tokenRejected">Token {{ count(row.caller.tokenRejected) }}</small>
          </td>
          <td v-if="isService" data-label="累计空闲超时" :class="{danger:row.timeouts}">
            <button v-if="row.timeouts" :aria-label="'查看 '+row.id+' 的空闲超时日志'"
                    title="在最近 100 条日志中查询空闲超时" @click="emit('logs',{service:row.id,reason:'idle_timeout'})">{{ count(row.timeouts) }}</button>
            <span v-else>0</span>
          </td>
        </tr>
      </tbody>
    </table>
    <div v-else class="empty" role="status">未找到匹配的{{ isService ? '服务' : '调用方或策略' }}</div>
    <footer>
      <span>{{ isService ? '在途请求含未结束的流和已升级连接' : '同一调用方在同一策略下共享额度。请求数和已知 AI Token 按分钟计，并发按在途计。' }}</span>
      <div v-if="pages > 1">
        <button class="icon-btn" :disabled="!page" aria-label="流量保护上一页" @click="page--"><ChevronLeft :size="15"/></button>
        {{ page + 1 }} / {{ pages }}
        <button class="icon-btn" :disabled="page + 1 >= pages" aria-label="流量保护下一页" @click="page++"><ChevronRight :size="15"/></button>
      </div>
    </footer>
  </section>
</template>

<style scoped>
.limits { container:limits / inline-size; overflow:hidden; font-size:12px }
header,h2,.tabs,footer,footer div,.usage > div { display:flex; align-items:center }
header { padding:15px 20px; gap:12px; flex-wrap:wrap }
h2 { font-size:15px; gap:7px }
h2 svg,.tabs [aria-pressed=true] { color:var(--blue) }
.tabs { gap:3px; background:#f1f4fa; padding:3px; border-radius:8px }
.tabs button { padding:0 11px; font-weight:550; color:var(--muted); height:25px; border-radius:6px }
.tabs [aria-pressed=true] { background:white; box-shadow:0 1px 3px #243e791a }
header label { margin-left:auto; position:relative }
header label svg { position:absolute; top:9px; left:10px; color:var(--muted) }
header label input { padding-left:30px; height:32px; font-size:12px }
table { table-layout:fixed }
td,th { text-align:right; overflow-wrap:anywhere; padding:11px 14px }
td:first-child, th:first-child { width:24%; text-align:left; padding-left:20px }
td:last-child, th:last-child { padding-right:20px }
.identity b,.identity small { display:block; white-space:nowrap; text-overflow:ellipsis; overflow:hidden }
.identity b { font-weight:550 }
.identity small { font-size:11.5px; color:var(--muted) }
.usage { width:30%; text-align:left }
@container limits (width >= 660px) {
  table:not(.services) .usage { width:39% }
}
.usage > div { gap:12px }
.usage > div + div { margin-top:4px }
.usage > div > em { width:39px; flex-shrink:0; font-size:12px }
td > small { display:block; color:var(--muted); font-size:11.5px; font-weight:400 }
.usage span { font-weight:600 }
.usage em { font-style:normal; font-weight:400; color:var(--muted) }
.track { flex:1; height:6px; border-radius:5px; background:#eaf1fc; overflow:hidden }
.track i { display:block; height:100%; border-radius:inherit; background:linear-gradient(90deg,#78b3ff,#3475f3) }
.full .track i { background:#e5a244 }
.full span { color:#925715 }
.danger { color:var(--danger); font-weight:600 }
td button { text-decoration:underline dotted; text-underline-offset:3px }
td button:hover { text-decoration-style:solid }
footer { padding:8px 14px 8px 20px; color:var(--muted); border-top:1px solid var(--subline); min-height:40px; gap:5px; flex-wrap:wrap }
footer div { margin-left:auto; gap:5px }
.icon-btn { width:26px; height:26px }
.empty { text-align:center; padding:22px; color:var(--muted) }
@container limits (width < 810px) {
  td,th { padding:10px 7px; font-size:12px }
  td:first-child, th:first-child { width:20%; padding-left:14px }
  td:last-child, th:last-child { padding-right:14px }
  .usage { width:27% }
  header,footer { padding-inline:14px }
}
@container limits (width < 660px) {
  header { gap:8px }
  header label { width:100% }
  table,tbody { display:block }
  thead { display:none }
  tr { display:grid; grid-template-columns:repeat(2,minmax(0,1fr)); gap:8px 10px; padding:12px 14px; border-top:1px solid var(--subline); border-bottom:none }
  .services tr { grid-template-columns:repeat(3,minmax(0,1fr)) }
  tr td,tr td:first-child,tr td:last-child { width:auto; padding:0; text-align:left }
  .identity,.usage { grid-column:1/-1 }
  .identity b,.identity small { white-space:normal; overflow-wrap:anywhere }
  td[data-label]::before { display:block; content:attr(data-label); color:var(--muted); font-size:11px; font-weight:400 }
  .services .usage { display:flex; gap:8px; align-items:center }
  .usage > div { flex:1; min-width:0; gap:8px }
}
@container limits (width < 350px) {
  .tabs { width:100% }
  .tabs button { flex:1 }
}
</style>
