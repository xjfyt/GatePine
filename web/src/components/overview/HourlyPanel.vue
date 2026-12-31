<script setup lang="ts">
import { computed, onBeforeUnmount, ref, shallowRef, useId, watch } from 'vue'
import { CalendarDays, CircleAlert, Clock3, Columns2, Download, RefreshCw } from 'lucide-vue-next'
import type { Context, HourlyStatus } from '../../types'
import { bytes, count, percent } from './display'
import { checked, hourlyCsv, queryHours, summarize, utc, windows, type HourlyReport } from './Hourly'
import HourlyChart from './HourlyChart.vue'
import HourlyCompare from './HourlyCompare.vue'

const props = defineProps<{api:Context['api'];status:HourlyStatus}>()
const ranges = computed(() => windows(props.status.retentionHours))
const hours = ref(ranges.value[0])
const report = shallowRef<HourlyReport>()
const pending = ref(false), failed = ref(false)
const compare = ref(false), compareId = useId()
const requested = computed(() => queryHours(hours.value,props.status.retentionHours,compare.value))
const info = computed(() => report.value ?? props.status)
// A comparison can read a wider snapshot. Do not add its older rows to
// the selected window, the chart or the local download.
const rows = computed(() => report.value?.series.slice(-hours.value) ?? [])
const totals = computed(() => summarize(rows.value))
const exportError = ref(false)
const downloadable = computed(() => rows.value.length>0 && !pending.value && !failed.value)
function download() {
  if (!downloadable.value) return
  exportError.value = false
  try {
    const {filename,csv} = hourlyCsv(rows.value)
    const link = document.createElement('a')
    const url = URL.createObjectURL(new Blob([csv],{type:'text/csv;charset=utf-8'}))
    try {
      link.href = url
      link.download = filename
      link.click()
    } finally {
      window.setTimeout(() => URL.revokeObjectURL(url),1000)
    }
  } catch {
    exportError.value = true
  }
}
const cards = computed(() => {
  const t = totals.value
  return [
    ['已结束请求', count(t.requests), '含四层事件'],
    ['错误',count(t.errors), '错误率 ' + percent(t.errors,t.requests)],
    ['入站流量',bytes(t.bytesIn),count(t.bytesIn) + ' B'],
    ['出站流量',bytes(t.bytesOut),count(t.bytesOut) + ' B'],
  ]
})
let serial = 0
let loadedHours = 0
function toggleComparison() {
  compare.value = !compare.value
  const available = report.value?.series.length
  if (compare.value && available && available < requested.value) void refresh()
}
async function refresh() {
  const id = ++serial
  const range = hours.value
  const size = requested.value
  if (loadedHours !== range) report.value = undefined
  pending.value = true
  failed.value = false
  exportError.value = false
  try {
    const data = await props.api<HourlyReport>('/metrics/hourly?hours=' + size)
    if (id !== serial) return
    if (!checked(data,props.status.retentionHours,size)) throw new Error()
    loadedHours = range
    report.value = data
  } catch {
    if (id === serial) failed.value = true
  } finally {
    if (id === serial) pending.value = false
  }
}
// Metrics polling is much faster than the archive. Refetch on a new
// snapshot or health transition, never on each real-time dashboard tick.
watch([hours, () => props.status.updatedAt, () => props.status.status,
  () => props.status.writeFailures, () => props.status.droppedMinutes,
  () => props.status.clockSkews],refresh,{immediate:true})
onBeforeUnmount(() => { serial++ })
</script>

<template>
  <section class="history" aria-label="小时历史">
    <div class="controls">
      <h2><CalendarDays :size="17"/>实例历史</h2>
      <time v-if="report?.updatedAt" :datetime="report.updatedAt">最后快照 {{ utc(report.updatedAt) }} UTC</time>
      <span v-else>整点汇总 · UTC</span>
      <div>
        <select v-model="hours" aria-label="历史时间范围">
          <option v-for="n in ranges" :key="n" :value="n">{{ n===status.retentionHours ? '全部 ' : '近 ' }}{{ n }} 小时</option>
        </select>
        <button class="btn" :disabled="pending" title="读取最新快照，不触发写入" @click="refresh">
          <RefreshCw :size="15" :class="{'gp-spin':pending}"/>刷新历史
        </button>
        <button class="btn" :aria-expanded="compare" :aria-controls="compare ? compareId : undefined"
                :disabled="!compare && (pending || failed)" title="比较最近两个已结束的 24 小时窗口" @click="toggleComparison">
          <Columns2 :size="15"/>时段对比
        </button>
        <button class="btn" :disabled="!downloadable" title="下载所选范围的全部小时汇总列" @click="download">
          <Download :size="15"/>导出 CSV
        </button>
      </div>
    </div>
    <div v-if="exportError" role="alert" class="warning">
      <CircleAlert :size="15"/>无法导出 CSV。请检查计数是否超出浏览器的精确整数范围，以及浏览器是否允许下载。
    </div>
    <div v-if="failed" role="alert" class="warning">
      <CircleAlert :size="15"/>查询失败。{{ report ? '仍显示上次查询的快照。' : '' }}请刷新历史。
    </div>
    <div v-if="info.status==='degraded' || info.writeFailures || info.droppedMinutes || info.clockSkews" role="status" class="warning">
      <CircleAlert :size="15"/>
      <span>{{ info.status==='degraded' ? '归档异常，仅展示已保存的数据。' : '本次运行出现过归档异常。' }}
        失败 {{ count(info.writeFailures) }} 次 · 丢弃 {{ count(info.droppedMinutes) }} 分钟 · 时钟异常 {{ count(info.clockSkews) }} 次
      </span>
    </div>
    <div v-if="pending && !report" class="panel placeholder" role="status">正在读取小时记录…</div>
    <template v-else-if="report">
      <HourlyCompare v-if="compare && !failed" :id="compareId" :rows="report.series"
                     :retention="status.retentionHours" :pending="pending" />
      <div v-if="!totals.observed" class="panel placeholder" role="status">
        <Clock3 :size="22"/><b>{{ report.status==='starting' ? '正在加载本机历史' : '暂无已保存的小时记录' }}</b>
        <span>{{ report.status==='degraded' ? '历史数据暂不可用，实时概览仍可查看。' : '首个分钟结束后将尝试写入，当前没有可用的小时样本。' }}</span>
      </div>
      <template v-else>
        <div class="cards">
          <div v-for="[name,value,hint] in cards" :key="name" class="panel">
            <span>{{ name }}</span><b>{{ value }}</b><small>{{ hint }}</small>
          </div>
        </div>
        <HourlyChart :key="hours" :rows="rows" :totals="totals" />
      </template>
      <footer>
        <span>按 UTC 整点汇总。缺口不计入合计，部分小时只计已观察时段。</span>
      </footer>
    </template>
  </section>
</template>

<style scoped>
.history { display:grid; gap:14px; min-width:0; grid-template-columns:minmax(0,1fr); color:var(--muted); font-size:12px }
.controls,.controls h2,.controls div,.warning,footer { display:flex; align-items:center; gap:10px; flex-wrap:wrap }
.controls h2,.cards b,.placeholder b { color:var(--text) }
.controls h2 svg,.placeholder svg { color:var(--blue) }
.controls div { margin-left:auto; gap:8px }
.controls select { width:auto; font-size:13px }
.controls button { padding:0 10px }
.controls button[aria-expanded=true] { color:var(--blue); border-color:#bdd3ff; background:var(--soft) }
.warning { border-radius:10px; border:1px solid #efd7ad; padding:12px; color:#855011; background:#fffaef; flex-wrap:nowrap }
.cards { display:grid; gap:12px; grid-template-columns:repeat(4,minmax(0,1fr)) }
.cards > div { display:grid; padding:15px 18px; gap:4px; overflow-wrap:anywhere }
.cards b { font-size:clamp(18px,2.25cqi,24px); font-weight:640; letter-spacing:-.025em }
.cards small { font-size:12px }
.placeholder { display:grid; place-content:center; justify-items:center; gap:8px; min-height:235px; padding:20px; text-align:center }
.placeholder b { font-size:15px }
footer { justify-content:space-between; gap:6px }
@container overview (max-width:700px) {
  .cards { grid-template-columns:repeat(2,minmax(0,1fr)); gap:9px }
  .cards > div { padding:12px }
}
@container overview (max-width:550px) {
  .controls div { flex:0 0 100%; display:grid; grid-template-columns:repeat(2,minmax(0,1fr)) }
  .controls select,.controls button { width:100%; padding-inline:6px }
}
@container overview (max-width:400px) {
  .cards b { font-size:16px }
}
</style>
