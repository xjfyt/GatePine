<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { ArrowRight, ChevronDown, ChevronLeft, ChevronRight, ChartNoAxesColumn } from 'lucide-vue-next'
import type { Config, Context, GatewayMetrics } from '../../types'
import type { LogScope } from './logFilter'
import { bytes, compact, count, percent, precise } from './display'
import { dimensions, label, measures, ranked, type Dimension, type Measure } from './ranking'

const props = defineProps<{ metrics: GatewayMetrics; published: Config; ctx: Context }>()
const emit = defineEmits<{ logs:[scope:LogScope] }>()
const category = ref<Dimension | null>(null)
const tabs = computed(() => (Object.keys(dimensions) as Dimension[]).filter(k => props.metrics[k]))
const dimension = computed(() => {
  if (category.value && tabs.value.includes(category.value)) return category.value
  if (props.metrics.services?.length) return 'services'
  if (props.metrics.apis?.length) return 'apis'
  return 'routes'
})
const sort = ref<Measure>('requests')
const available = computed(() => (Object.keys(measures) as Measure[]).filter(k => k !== 'p95Ms' || dimension.value !== 'routes'))
const order = computed(() => available.value.includes(sort.value) ? sort.value : 'requests')
const columns = computed(() => available.value.filter(k => !['transfer','errorRate'].includes(k) || order.value === k))
const rows = computed(() => ranked(props.metrics, props.published, dimension.value, order.value))
const peak = computed(() => rows.value[0]?.[order.value] || 1)
const page = ref(0)
const size = 5
const pages = computed(() => Math.max(1, Math.ceil(rows.value.length / size)))
const shown = computed(() => rows.value.slice(page.value * size, (page.value + 1) * size))
watch([dimension, order], () => { page.value = 0 })
watch(pages, n => { page.value = Math.min(page.value, n - 1) })

function display(key: Measure, n: number | null, exact = false) {
  if (n == null) return '—'
  if (key === 'errorRate') return percent(n,1)
  if (key === 'p95Ms') return (exact ? n : precise(n)) + ' ms'
  if (key === 'bytesIn' || key === 'bytesOut' || key === 'transfer') return exact ? count(n) + ' B' : bytes(n)
  return n >= 100000 && !exact ? compact(n) : count(n)
}
const empty = computed(() => {
  if (dimension.value === 'services') return '完成首次服务转发后显示服务统计'
  if (dimension.value === 'apis') return 'HTTP 请求匹配路由后，按路由和方法统计'
  return props.published.routes.length ? '完成首次访问后显示路由统计' : '发布站点或转发规则后即可接收流量'
})
</script>

<template>
  <section class="panel ranking">
    <header>
      <h2>访问排行</h2>
      <div v-if="tabs.length > 1" class="tabs" role="group" aria-label="排行维度">
        <button v-for="tab in tabs" :key="tab" :aria-pressed="dimension === tab" @click="category = tab">{{ dimensions[tab] }}</button>
      </div>
      <label>
        <select :value="order" aria-label="排行依据" @change="sort = ($event.target as HTMLSelectElement).value as Measure">
          <option v-for="key in available" :key="key" :value="key">按{{ measures[key] }}</option>
        </select>
        <ChevronDown :size="13" />
      </label>
    </header>
    <table v-if="shown.length" :aria-label="dimensions[dimension] + '按' + measures[order] + '降序排列'">
      <thead>
        <tr>
          <th>{{ dimension === 'apis' ? '方法 · 路由' : dimensions[dimension] }}</th>
          <th v-for="key in columns" :key="key" :aria-sort="order === key ? 'descending' : undefined">
            <button :class="{ selected: order === key }" @click="sort = key">{{ measures[key] }}</button>
          </th>
        </tr>
      </thead>
      <tbody>
        <tr v-for="(row, i) in shown" :key="row.id + '/' + row.method">
          <td :title="[row.method, row.id, row.note].filter(Boolean).join(' · ')">
            <div class="identity">
              <span>{{ page * size + i + 1 }}</span>
              <div>
                <div class="truncate"><b v-if="row.method">{{ row.method }}</b>{{ label(row.id) }}</div>
                <small v-if="row.note" class="truncate">{{ row.note }}</small>
              </div>
            </div>
          </td>
          <td v-for="key in columns" :key="key" :data-label="measures[key]" :title="display(key, row[key], true)"
              :class="{ selected: order === key, danger: (key === 'errors' || key === 'errorRate') && row.errors }">
            <button v-if="key === 'errors' && row.errors && row.id !== '<other>'" class="drill" :aria-label="'查看 ' + [row.method,row.id].filter(Boolean).join(' ') + ' 的最近错误日志'"
                    title="按当前维度筛选最近 100 条日志" @click="emit('logs',dimension === 'services' ? {status:'error',service:row.id} : {status:'error',route:row.id,method:row.method})">{{ display(key,row[key]) }}</button>
            <span v-else>{{ display(key, row[key]) }}</span>
            <div v-if="order === key" class="track"><i :style="{ width: 100 * (row[key] ?? 0) / peak + '%' }" /></div>
          </td>
        </tr>
      </tbody>
    </table>
    <div v-else class="missing">
      <ChartNoAxesColumn :size="22" />
      {{ empty }}
      <button v-if="!published.routes.length && ctx.role !== 'viewer'" class="btn small" @click="ctx.navigate('sites')">前往网站管理<ArrowRight :size="13" /></button>
    </div>
    <footer>
      <button v-if="dimension === 'services'" @click="ctx.navigate('services')">查看服务<ArrowRight :size="13" /></button>
      <button v-else @click="ctx.navigate('routes')">查看路由<ArrowRight :size="13" /></button>
      <span>启动至今 · {{ count(rows.length) }} 项</span>
      <div v-if="pages > 1">
        <button class="icon-btn" :disabled="!page" aria-label="排行上一页" @click="page--"><ChevronLeft :size="15" /></button>
        {{ page + 1 }} / {{ pages }}
        <button class="icon-btn" :disabled="page + 1 >= pages" aria-label="排行下一页" @click="page++"><ChevronRight :size="15" /></button>
      </div>
    </footer>
  </section>
</template>

<style scoped>
.ranking { container:ranking / inline-size; overflow:hidden; display:flex; flex-direction:column }
header,.tabs,footer,footer div,.identity,.missing { display:flex; align-items:center }
header { padding:16px 20px; gap:10px; flex-wrap:wrap }
h2 { font-size:15px; margin-right:auto }
.tabs { background:#f1f4fa; border-radius:8px; padding:3px; gap:2px }
.tabs button { font-weight:500; color:var(--muted); font-size:12px; border-radius:6px; padding:0 12px; height:25px }
.tabs [aria-pressed=true] { color:var(--blue); background:white; box-shadow:0 1px 3px #243e791a,0 0 0 1px #1a457308 }
header label { position:relative; color:#364a6c }
header label svg { position:absolute; top:9px; right:8px; pointer-events:none }
header select { width:auto; appearance:none; height:31px; border-color:var(--line); padding:0 25px 0 10px; font-size:12px }
th,td { white-space:nowrap; text-align:right; padding:10px 9px }
th:first-child,td:first-child { padding-left:20px; text-align:left }
th:last-child,td:last-child { padding-right:20px }
td { height:53px; font-size:12.5px }
td[data-label] { white-space:normal; overflow-wrap:anywhere }
td:first-child { max-width:26cqw; width:26% }
.selected,.tabs button:hover,th button:hover { color:var(--blue); font-weight:600 }
.danger { color:var(--danger) }
.identity { gap:9px }
.identity span { font-weight:550; color:var(--muted); font-size:11px; border-radius:6px; padding:2px 4px; min-width:21px; text-align:center; background:var(--bg) }
tr:nth-child(-n+3) .identity span { color:var(--blue); background:var(--soft) }
.identity > div { min-width:0; font-weight:550 }
.identity b { color:var(--blue); font-size:11px; margin-right:5px }
.truncate { display:block; overflow:hidden; text-overflow:ellipsis; white-space:nowrap }
small { font-size:11.5px; margin-top:1px; font-weight:400; color:var(--muted) }
.track { height:3px; width:100%; background:#edf2fa; margin-top:4px; border-radius:6px; direction:rtl }
.track i { display:block; height:100%; border-radius:6px; background:linear-gradient(90deg,#78b3ff,#3475f3) }
.drill { font-weight:600; text-decoration:underline dotted; text-underline-offset:3px }
.drill:hover { text-decoration-style:solid }
.danger .track i { background:#df6578 }
footer { padding:8px 14px 8px 20px; gap:12px; min-height:48px; border-top:1px solid var(--subline); font-size:12px; color:var(--muted); margin-top:auto; flex-wrap:wrap }
footer > button { color:var(--blue); font-weight:550; gap:4px; margin-right:auto }
footer > button:hover { text-decoration:underline; text-underline-offset:3px }
footer div { gap:4px }
footer .icon-btn { width:28px; height:28px }
.missing { flex:1; flex-direction:column; justify-content:center; gap:10px; font-size:13px; color:var(--muted); padding:24px; min-height:140px; text-align:center }
.missing svg { color:#7392c6 }
@container ranking (width < 700px) {
  th,td { padding-inline:5px; font-size:12px }
  th:first-child,td:first-child { padding-left:14px }
  th:last-child,td:last-child { padding-right:14px }
  .identity { gap:5px }
}
@container ranking (width < 560px) {
  header { padding:14px }
  .tabs button { padding-inline:9px }
  table,tbody { display:block }
  thead { display:none }
  tr { display:grid; grid-template-columns:repeat(3,minmax(0,1fr)); padding:10px 14px; gap:6px 10px }
  td,td:first-child,td:last-child { text-align:left; padding:0; height:auto; white-space:normal; overflow-wrap:anywhere }
  td:first-child { grid-column:1/-1; max-width:none; width:auto }
  td[data-label]::before { content:attr(data-label); color:var(--muted); margin-right:5px; font-size:11px; font-weight:400 }
  .track { direction:ltr; width:75% }
  footer { padding-inline:14px; gap:5px }
}
@container ranking (width < 380px) {
  .tabs { order:3; width:100% }
  .tabs button { flex:1 }
  td[data-label]::before { display:block }
  footer > span { display:none }
}
</style>
