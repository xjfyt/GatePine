<script setup lang="ts">
import { computed, reactive, shallowRef } from 'vue'
import { ArrowDownWideNarrow, ChevronDown, Download, ListFilter, Pause, Play, Search, X } from 'lucide-vue-next'
import type { Config, GatewayMetrics, LogEntry } from '../../types'
import { precise } from './display'
import { filterLogs } from './logFilter'
import { label } from './ranking'

const props = defineProps<{ metrics: GatewayMetrics; published: Config; initialStatus: string }>()
const defaults = { query:'', status:'all', method:'', minimumMs:0 }
const filters = reactive({ ...defaults, status:props.initialStatus || 'all', slowestFirst:false })
const hasFilters = computed(() => filters.query || filters.method || filters.status !== 'all' || filters.minimumMs)
const frozen = shallowRef<LogEntry[] | null>(null)
const logs = computed(() => frozen.value ?? props.metrics.logs)
const methods = computed(() => [...new Set([...logs.value.map(row => row.method), filters.method].filter(Boolean))].sort())
const notes = computed(() => new Map(props.published.routes.map(row => [row.id, row.note?.trim() ?? ''])))
const rows = computed(() => filterLogs(logs.value, notes.value, filters))
const peak = computed(() => Math.max(0, ...rows.value.map(row => row.durationMs)))
const errors = computed(() => rows.value.filter(row => row.status >= 400).length)
const timestamp = new Intl.DateTimeFormat('zh-CN', {
  month:'2-digit', day:'2-digit', hour:'2-digit', minute:'2-digit', second:'2-digit',
  fractionalSecondDigits:3, hourCycle:'h23',
})

function displayTime(time: string) {
  const value = Date.parse(time)
  return Number.isFinite(value) ? timestamp.format(value) : '—'
}
function duration(ms: number) {
  if (ms >= 1000) return precise(ms / 1000) + ' s'
  return ms > 0 && ms < 1 ? precise(ms * 1000) + ' μs' : precise(ms) + ' ms'
}
function download() {
  const blob = new Blob([JSON.stringify(rows.value, null, 2)], { type:'application/json' })
  const link = document.createElement('a')
  link.href = URL.createObjectURL(blob)
  link.download = 'gatepine-access-' + new Date().toISOString().replace(/[:.]/g, '-') + '.json'
  link.click()
  setTimeout(() => URL.revokeObjectURL(link.href), 1000)
}
</script>

<template>
  <section class="panel log-panel" aria-label="访问记录">
    <div class="filters">
      <label class="lookup">
        <Search :size="16" />
        <input v-model="filters.query" type="search" aria-label="搜索访问日志" placeholder="搜索路由、备注、上游或状态码">
      </label>
      <label>
        <select v-model="filters.method" aria-label="按请求方法筛选">
          <option value="">全部方法</option>
          <option v-for="item in methods" :key="item" :value="item">{{ item }}</option>
        </select>
        <ChevronDown :size="14" />
      </label>
      <label>
        <select v-model="filters.status" aria-label="按状态码筛选">
          <option value="all">全部状态</option>
          <option value="error">仅错误</option>
          <option v-for="item in [1,2,3,4,5]" :key="item" :value="String(item)">{{ item }}xx</option>
        </select>
        <ChevronDown :size="14" />
      </label>
      <label>
        <select v-model="filters.minimumMs" aria-label="按最小耗时筛选">
          <option :value="0">全部耗时</option>
          <option v-for="ms in [1,10,100,500,1000,5000]" :key="ms" :value="ms">≥ {{ duration(ms) }}</option>
        </select>
        <ChevronDown :size="14" />
      </label>
      <div class="actions">
        <button class="btn" :aria-pressed="!!frozen" @click="frozen = frozen ? null : logs.slice()">
          <Play v-if="frozen" :size="14" /><Pause v-else :size="14" />{{ frozen ? '恢复刷新' : '暂停刷新' }}
        </button>
        <button class="btn" :disabled="!rows.length" title="导出当前列表的原始记录，不含路由备注" @click="download"><Download :size="15" />导出 JSON</button>
      </div>
    </div>
    <div class="caption">
      <span class="readout" :class="{ paused:frozen }">
        <i />{{ frozen ? '已暂停列表刷新' : '最近 100 条访问记录' }}
      </span>
      <span>显示 <b>{{ rows.length }}</b> / {{ logs.length }} 条</span>
      <span v-if="errors">错误 <b class="danger">{{ errors }}</b></span>
      <button v-if="hasFilters" class="link" @click="Object.assign(filters, defaults)"><X :size="13"/>清除筛选</button>
      <button class="order" :aria-pressed="filters.slowestFirst" :title="filters.slowestFirst ? '切换为最新优先' : '切换为耗时最长优先'"
              @click="filters.slowestFirst = !filters.slowestFirst">
        <ArrowDownWideNarrow :size="14" />{{ filters.slowestFirst ? '耗时最长优先' : '最新优先' }}
      </button>
    </div>
    <table v-if="rows.length" aria-label="访问日志">
      <thead><tr>
        <th class="time">本地时间</th><th class="method">方法</th><th>路由</th><th class="status">状态码</th>
        <th class="elapsed" title="横条长度相对当前列表中的最大耗时">耗时</th><th>上游地址</th>
      </tr></thead>
      <tbody>
        <tr v-for="(row, index) in rows" :key="row.time + '-' + index">
          <td :title="row.time" class="time mono">{{ displayTime(row.time) }}</td>
          <td class="method mono" :title="row.method">{{ row.method }}</td>
          <td class="route" :title="[row.route, notes.get(row.route)].filter(Boolean).join(' · ')">
            {{ label(row.route) || '—' }}
            <small v-if="notes.get(row.route)">{{ notes.get(row.route) }}</small>
          </td>
          <td class="status">
            <span class="badge mono" :class="row.status >= 500 ? 'bad' : row.status >= 400 ? 'warn' : 'ok'">{{ row.status }}</span>
          </td>
          <td class="elapsed" :title="row.durationMs + ' ms'">
            <div>
              <span>{{ duration(row.durationMs) }}</span>
              <div class="track" aria-hidden="true">
                <i v-if="row.durationMs" :style="{ width:100 * row.durationMs / peak + '%' }" />
              </div>
            </div>
          </td>
          <td class="upstream mono" :title="row.upstream">{{ !row.upstream || row.upstream === '-' ? '—' : row.upstream }}</td>
        </tr>
      </tbody>
    </table>
    <div v-else class="blank" role="status">
      <ListFilter :size="23" />
      <b>{{ logs.length ? '没有符合筛选条件的记录' : '暂无访问记录' }}</b>
      <span>{{ logs.length ? '请调整搜索词或筛选条件。' : '网关完成请求或转发后，记录会显示在这里。' }}</span>
    </div>
  </section>
</template>

<style scoped>
.log-panel { overflow:hidden; container:log / inline-size; font-variant-numeric:tabular-nums }
.filters,.actions,.caption,.readout,.elapsed > div { display:flex; align-items:center; gap:9px }
.filters { padding:18px 20px 0; flex-wrap:wrap }
.filters label { position:relative; width:110px; min-width:0 }
.filters label svg { position:absolute; right:10px; top:50%; transform:translateY(-50%); color:var(--muted); pointer-events:none }
.filters .lookup { flex:1 0 min(230px,100%); max-width:370px }
.filters .lookup svg { left:11px }
.filters input,.filters select { font-size:13px }
.filters input { padding-left:35px }
.filters select { appearance:none; padding-right:29px; text-overflow:ellipsis; cursor:pointer }
.actions { margin-left:auto }
.caption { flex-wrap:wrap; padding:12px 20px 14px; gap:8px 16px; font-size:12px; color:var(--muted) }
.caption b { color:var(--text); font-weight:600 }
.caption .danger { color:var(--danger) }
.readout i { width:6px; height:6px; background:var(--blue); border-radius:50%; box-shadow:0 0 0 3px var(--soft) }
.paused i { background:#cb8524; box-shadow:0 0 0 3px #fff3da }
.caption button { gap:4px; font-weight:500; min-height:24px }
.order { margin-left:auto }
.order[aria-pressed=true],.caption button:hover,.link,.btn[aria-pressed=true] { color:var(--blue) }
table { table-layout:fixed; border-top:1px solid var(--subline) }
td,th { padding:11px 12px; white-space:nowrap; text-overflow:ellipsis; overflow:hidden }
.time { width:184px; padding-left:20px }
.method,.status { width:86px }
.elapsed { width:clamp(130px,16cqw,185px) }
.mono { font-size:12px }
td.time,.upstream,small { color:var(--muted) }
td.method,.route { font-weight:550 }
.status span { border-radius:6px; font-weight:600 }
small { display:block; font-size:11.5px; font-weight:400; overflow:hidden; text-overflow:ellipsis }
.elapsed > div { font-size:12px; justify-content:space-between }
.track { width:43%; height:4px; background:var(--subline); border-radius:4px }
.track i { display:block; height:100%; min-width:2px; border-radius:inherit; background:linear-gradient(90deg,#77acfc,#3473ed) }
.blank { display:grid; justify-items:center; align-content:center; text-align:center; border-top:1px solid var(--subline); min-height:230px; padding:28px; color:var(--muted); font-size:13px; gap:6px }
.blank b { color:var(--text); font-size:14px }
.blank svg { color:var(--blue); margin-bottom:8px }
@container log (width < 890px) {
  .filters .lookup { max-width:none }
  .filters label:not(.lookup) { width:103px }
  .actions { width:100%; justify-content:flex-end }
  .filters { padding:14px 14px 0 }
  .caption { padding-inline:14px; gap:5px 12px }
  td,th { padding-inline:6px }
  .time { width:168px; padding-left:14px }
  .status,.method { width:72px }
  .elapsed { width:110px }
}
@container log (width < 740px) {
  table,tbody { display:block }
  thead { display:none }
  tr { display:grid; grid-template-columns:auto minmax(0,1fr) auto; grid-template-areas:'time time status' 'method route route' 'upstream upstream elapsed'; align-items:center; padding:14px; gap:6px 10px }
  tbody tr td[class] { width:auto; white-space:normal; overflow-wrap:anywhere; padding:0; overflow:visible }
  td.time { grid-area:time }
  td.method { grid-area:method; align-self:start; line-height:20px; max-width:20cqw }
  td.status { grid-area:status; justify-self:end }
  .route { grid-area:route }
  .elapsed { grid-area:elapsed; justify-self:end }
  .upstream { grid-area:upstream }
  .upstream::before { content:'上游 '; font-family:inherit }
  .track { width:40px }
}
@container log (width < 600px) {
  .filters { gap:8px 6px }
  .filters .lookup { flex-basis:100% }
  .filters label:not(.lookup) { flex:1 }
  .filters select { padding-inline:7px 19px; font-size:12px }
  .filters label:not(.lookup) svg { right:5px }
  .actions button { flex:1 }
  .caption .readout { width:100% }
}
@container log (width < 340px) {
  .track { display:none }
  .caption { column-gap:8px }
  .filters select { padding-inline:4px 16px }
  .filters label:not(.lookup) svg { right:3px; width:11px }
}
</style>
