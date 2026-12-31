<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, useId, watch } from 'vue'
import { Activity, ArrowUpRight, ChartColumn, ChartSpline, ChevronDown, Pin } from 'lucide-vue-next'
import { axisStep, minuteTicks, position, sampleAt } from './components/overview/chart'
import { minuteSample, type MinuteSample } from './components/overview/logFilter'
import type { GatewayMetrics } from './types'
import { bytes, compact, count, curves, minuteLatency, precise, type TrendKind } from './components/overview/display'

const props = defineProps<{ points:GatewayMetrics['series']; logs:GatewayMetrics['logs']; http?:boolean; pending?:number }>()
const emit = defineEmits<{ minute:[sample:MinuteSample] }>()
const fields = {
  请求量: [{ field: 'requests', name: '请求', color: '#2667ef' }, { field: 'errors', name: '错误', color: '#e98438' }],
  流量: [{ field: 'bytesIn', name: '入站', color: '#745be1' }, { field: 'bytesOut', name: '出站', color: '#2271f8' }],
  延迟: [{ field: 'p95Ms', name: 'P95 峰值', color: '#775adb' }],
} as const
const kind = defineModel<TrendKind>({ required:true })
const mode = ref<'line' | 'bar' | null>(null)
const hidden = ref<string>()
const pinned = ref<string>()
const bars = computed(() => mode.value ? mode.value === 'bar' : points.value.length < 4)
const minutes = defineModel<number>('minutes', { required:true })
const hover = ref<number | null>(null)
const gradient = useId()
const points = computed(() => props.points)
watch(kind, () => { hidden.value = undefined; clear() })
watch(points, series => {
  if (pinned.value && !series.some(p => p.time === pinned.value)) clear()
})
const last = computed(() => points.value.length - 1)
const selected = computed(() => {
  const index = pinned.value ? points.value.findIndex(p => p.time === pinned.value) : -1
  return index < 0 ? Math.min(last.value, hover.value ?? last.value) : index
})
const focused = computed(() => hover.value !== null || !!pinned.value)
// Hover never scans the log window. A pinned minute is located by its
// timestamp so a poll crossing a minute boundary cannot silently retarget it.
const sample = computed(() => {
  if (kind.value !== '请求量' || !pinned.value || hidden.value === 'errors') return
  const point = points.value.find(p => p.time === pinned.value)
  if (point) return minuteSample(point, props.logs, point === points.value.at(-1))
})
const columns = computed(() => fields[kind.value].map(c => {
  const values = points.value.map(p => c.field === 'p95Ms' ? minuteLatency(p, !!props.http) : p[c.field])
  const name = c.field === 'p95Ms' && props.http ? 'HTTP P95 峰值' : c.name
  return { ...c, name, values, total: values.reduce<number>((a, b) => a + (b ?? 0), 0) }
}))
const visible = computed(() => columns.value.filter(c => c.field !== hidden.value))
function toggle(field: string) {
  hidden.value = hidden.value === field ? undefined : field
  if (hidden.value === 'errors') clear()
}
const peak = computed(() => Math.max(0, ...visible.value.flatMap(c => c.values.map(n => n ?? 0))))
const hasSamples = computed(() => peak.value > 0 || (kind.value === '延迟' && columns.value[0]?.values.some(n => n != null)))

const step = computed(() => axisStep(peak.value, kind.value === '延迟'))
const x = (i: number) => position(i, points.value.length, bars.value)
const y = (n: number) => 100 - 25 * n / step.value
const lines = computed(() => visible.value.map(c => ({
  ...c,
  paths: !bars.value && (c.total || c.field === 'p95Ms') ? curves(c.values, 4 * step.value) : [],
  current: c.values[selected.value] ?? null,
})))
const barLines = computed(() => lines.value.filter(line => line.total || line.field === 'p95Ms'))
const empty = computed(() => {
  if (kind.value === '延迟' && props.http) return '暂无 HTTP 耗时样本'
  if (!points.value.length || kind.value === '延迟') return '暂无采样数据'
  if (props.pending && kind.value === '请求量') return '等待请求结束'
  if (visible.value.length === 1) return '暂无' + visible.value[0].name + (kind.value === '流量' ? '流量' : '')
  return kind.value === '流量' ? '暂无流量' : '暂无请求'
})
const plot = ref<HTMLElement>()
const slider = ref<HTMLElement>()
const width = ref(320)
let observer: ResizeObserver | undefined
onMounted(() => {
  observer = new ResizeObserver(([entry]) => { width.value = entry.contentRect.width })
  observer.observe(plot.value!)
})
onBeforeUnmount(() => observer?.disconnect())
const ticks = computed(() => minuteTicks(points.value.length, width.value, bars.value))
const timeFormat = new Intl.DateTimeFormat('zh-CN', { hour: '2-digit', minute: '2-digit', hourCycle: 'h23' })
function clock(i: number) {
  const value = Date.parse(points.value[i]?.time ?? '')
  return Number.isFinite(value) ? timeFormat.format(value) : '—'
}
function format(n: number | null, exact = false) {
  if (n === null) return '—'
  if (kind.value === '延迟') return precise(n) + ' ms'
  if (kind.value === '流量') return exact ? count(n) + ' B' : bytes(n)
  if (exact) return count(n) + ' 次'
  return n < 1e5 ? count(n) : compact(n)
}
function track(event: MouseEvent) {
  const rect = (event.currentTarget as HTMLElement).getBoundingClientRect()
  const ratio = (event.clientX - rect.left) / rect.width
  hover.value = sampleAt(ratio, points.value.length, bars.value)
}
function pin(event?: MouseEvent) {
  if (event) track(event)
  const time = points.value[event && hover.value !== null ? hover.value : selected.value]?.time
  pinned.value = time === pinned.value ? undefined : time
}
function unpin() {
  slider.value?.focus({preventScroll:true})
  clear()
}
function inspectMinute() {
  if (sample.value?.retained) emit('minute',sample.value)
}
function clear() {
  pinned.value = undefined
  hover.value = null
}
function leave(event: PointerEvent) {
  // Taps fire pointerleave immediately. Keep the selected sample until blur.
  if (event.pointerType !== 'touch') hover.value = null
}
function move(delta: number) {
  hover.value = Math.min(last.value, Math.max(0, selected.value + delta))
  pinned.value = undefined
}
const description = computed(() => [clock(selected.value), ...lines.value.map(c => (c.field === 'p95Ms' ? 'P95' : c.name) + format(c.current, true))].join('，'))
</script>

<template>
  <section class="panel traffic" :aria-label="'近 ' + minutes + ' 分钟流量趋势'">
    <div class="top">
      <h2>流量趋势</h2>
      <div class="switcher" role="group" aria-label="图表指标">
        <button v-for="(_, label) in fields" :key="label" type="button" :aria-pressed="kind === label"
                @click="kind = label; hover = null">{{ label }}</button>
      </div>
      <label>
        <select v-model="minutes" aria-label="趋势时间范围" @change="clear">
          <option v-for="n in [15, 30, 60]" :key="n" :value="n">近 {{ n }} 分钟</option>
        </select>
        <ChevronDown :size="13" />
      </label>
      <button class="mode" :aria-label="bars ? '切换为折线图' : '切换为柱状图'" :title="bars ? '切换为折线图' : '切换为柱状图'"
              @click="mode = bars ? 'line' : 'bar'">
        <ChartSpline v-if="bars" :size="16"/><ChartColumn v-else :size="16"/>
      </button>
    </div>
    <div class="key">
      <button v-for="line in columns" :key="line.field" :disabled="columns.length === 1"
              :aria-pressed="hidden !== line.field" :title="columns.length > 1 ? '显示或隐藏' + line.name : undefined" @click="toggle(line.field)">
        <i :style="{ background: line.color }" />{{ line.name }}
        <strong>{{ !points.length ? '—' : line.field === 'p95Ms' ? format(hasSamples ? peak : null) : format(line.total) }}</strong>
      </button>
      <small>{{ points.length && points.length < minutes ? '启动至今 · ' + points.length + ' 个采样点' : '每分钟采样' }}</small>
    </div>
    <div ref="plot" class="plot" :class="{ wide: kind !== '请求量', first: points.length === 1, unsampled: !hasSamples && kind === '延迟' }">
      <div v-for="n in 5" :key="n" class="grid" :style="{ top: (n - 1) * 25 + '%' }">
        <span>{{ format((5 - n) * step) }}</span>
      </div>
      <div v-for="idx in ticks" :key="idx" class="tick" :style="{ left: x(idx) + '%' }">
        {{ clock(idx) }}
      </div>
      <div v-if="!hasSamples" class="empty">
        <Activity :size="18" aria-hidden="true" />{{ empty }}
      </div>
      <template v-else>
        <div v-if="bars" class="bars" aria-hidden="true">
          <div v-for="(point, i) in points" :key="point.time" :class="{ active: focused && i === selected }">
            <span v-for="line in barLines" :key="line.field" :style="{ height:(100 - y(line.values[i] ?? 0)) + '%', '--series':line.color }" />
          </div>
        </div>
        <svg v-else viewBox="0 0 100 100" preserveAspectRatio="none" aria-hidden="true">
          <g v-for="line in lines" :key="line.field">
            <defs>
              <linearGradient :id="gradient + line.field" x1="0" y1="0" x2="0" y2="100" gradientUnits="userSpaceOnUse">
                <stop offset="0" :stop-color="line.color" stop-opacity=".25" />
                <stop offset=".65" :stop-color="line.color" stop-opacity=".08" />
                <stop offset="1" :stop-color="line.color" stop-opacity=".015" />
              </linearGradient>
            </defs>
            <g v-for="(segment, j) in line.paths" :key="j">
              <path :d="segment.area" :fill="'url(#' + gradient + line.field + ')'" />
              <path :d="segment.line" fill="none" :stroke="line.color" stroke-width="2.25" vector-effect="non-scaling-stroke" />
            </g>
          </g>
        </svg>
        <template v-for="line in lines" :key="line.field">
          <template v-for="(segment, j) in line.paths" :key="j">
            <i v-if="!bars && segment.dot" class="single" :style="{ ...segment.dot, background: line.color }" />
          </template>
        </template>
        <div ref="slider" class="target" tabindex="0" role="slider" aria-label="按分钟查看流量"
             :aria-valuemin="0" :aria-valuemax="last" :aria-valuenow="selected" :aria-valuetext="description"
             @pointermove="track" @pointerdown="track" @pointerleave="leave" @blur="hover=null" @click="pin"
             @focus="hover ??= last" @keydown.left.prevent="move(-1)" @keydown.right.prevent="move(1)"
             @keydown.home.prevent="move(-last)" @keydown.end.prevent="move(last)" @keydown.esc="clear"
             @keydown.enter.prevent="pin()" @keydown.space.prevent="pin()">
          <div v-if="!bars" class="focus" :class="{ visible: focused }" :style="{ left: x(selected) + '%' }">
            <template v-for="line in lines" :key="line.field">
              <i v-if="line.paths.length && line.current !== null" :style="{ background: line.color, top: y(line.current) + '%' }" />
            </template>
          </div>
          <div v-if="focused" class="tip" :style="{ left: x(selected) + '%' }" :class="{ flip: x(selected) > 50 }">
            <div><Pin v-if="pinned" :size="12"/>{{ clock(selected) }} <span>{{ pinned ? '已固定' : selected === last ? '本分钟' : '点击固定' }}</span></div>
            <div v-for="line in lines" :key="line.field">
              <i :style="{ background: line.color }" />{{ line.field === 'p95Ms' ? 'P95' : line.name }}<b>{{ format(line.current, true) }}</b>
            </div>
          </div>
        </div>
      </template>
    </div>
    <section v-if="sample" class="detail" aria-label="分钟错误样本" @keydown.esc.prevent="unpin">
      <div aria-live="polite">
        <strong>{{ clock(selected) }}</strong>
        <span v-if="sample.current">截至本次采样</span>
        <span :class="{fault:sample.errors}">错误 {{ count(sample.errors) }} 次</span>
        <span v-if="sample.retained">留存 {{ count(sample.retained) }} 条</span>
        <span v-else-if="sample.errors">最近 100 条未保留本分钟错误</span>
      </div>
      <button v-if="sample.retained" type="button" aria-label="查看本分钟错误样本" @click="inspectMinute">
        查看样本<ArrowUpRight :size="14" aria-hidden="true"/>
      </button>
    </section>
    <div v-else-if="pending" class="detail" :class="{past:focused && selected!==last}">
      <div><strong>当前处理中 {{ count(pending) }}</strong><span>暂无已结束记录</span></div>
      <span>流量随传输更新，耗时与错误在结束时统计。</span>
    </div>
  </section>
</template>

<style scoped>
.traffic { min-height:322px; min-width:0; padding:18px 20px 16px; container-type:inline-size; display:flex; flex-direction:column; font-variant-numeric:tabular-nums }
.top,.switcher,.key,.key button,.tip div,.empty { display:flex; align-items:center }
.top { gap:10px; flex-wrap:wrap }
.top h2 { font-size:15px; margin-right:auto }
.top label { position:relative; color:#364a6c }
.top label svg { position:absolute; right:8px; top:9px; pointer-events:none }
.top select { width:auto; font-size:12px; height:31px; padding:0 25px 0 10px; appearance:none; border-color:var(--line) }
.switcher { border-radius:8px; background:#f1f4fa; padding:3px; gap:2px }
.switcher button { color:var(--muted); border-radius:6px; height:25px; padding:0 11px; font-size:12px; font-weight:500 }
.switcher button:hover { color:var(--blue) }
.switcher button[aria-pressed=true] { background:white; color:var(--blue); box-shadow:0 1px 3px #243e791a,0 0 0 1px #1a457308 }
.key { margin:15px 0 0; font-size:12px; gap:18px; flex-wrap:wrap; color:var(--muted) }
.key button { gap:6px; padding-block:2px }
.key button:disabled { opacity:1; cursor:default }
.key button[aria-pressed=false] { text-decoration:line-through; opacity:.55 }
.key button:hover:not(:disabled) { color:var(--blue) }
.mode { height:31px; width:31px; border-radius:8px; border:1px solid var(--line); color:var(--muted) }
.mode:hover { color:var(--blue); border-color:#b6c9eb; background:var(--hover) }
.bars,.bars > div { position:absolute; inset:0; display:flex }
.bars > div { position:relative; flex:1; justify-content:center; align-items:flex-end; gap:min(3px,3%); min-width:0 }
.bars > div.active { background:#326ad009 }
.bars span { width:40%; max-width:30px; border-radius:4px 4px 0 0; background:linear-gradient(var(--series),color-mix(in srgb,var(--series) 62%,white)) }
.bars .active span { background:var(--series) }
.key strong { color:var(--text); font-weight:600 }
.key small { margin-left:auto; font-size:12px }
.traffic i { display:block; border-radius:50%; width:7px; height:7px; flex:none }
.detail,.detail > div { display:flex; align-items:center; flex-wrap:wrap; gap:4px 12px }
.detail { margin-top:12px; padding-top:10px; border-top:1px solid var(--subline); color:var(--muted); font-size:12px; line-height:1.6; justify-content:space-between }
.detail.past { visibility:hidden }
.detail strong { font-weight:600; color:var(--text) }
.detail .fault { color:var(--danger) }
.detail button { color:var(--blue); font-size:12px; font-weight:560; min-height:30px; gap:4px; padding:3px 9px; border-radius:7px; background:var(--soft) }
.detail button:hover { background:#e1ecff }
.traffic:has(.detail) .plot { min-height:154px }
.plot { position:relative; flex:1; margin:22px 16px 27px 45px; color:var(--muted); font-size:11px }
.plot.wide { margin-left:66px }
.plot.unsampled { margin-left:16px }
.unsampled .grid span { display:none }
.grid { position:absolute; width:100%; border-top:1px dashed #e1e7f1 }
.grid span { position:absolute; right:calc(100% + 10px); transform:translateY(-50%); white-space:nowrap }
.tick { position:absolute; top:calc(100% + 11px); transform:translateX(-50%) }
.empty { gap:8px; position:absolute; top:50%; left:50%; transform:translate(-50%,-50%); padding:5px 10px; font-size:13px; background:white; white-space:nowrap }
.plot > svg,.target { position:absolute; inset:0; width:100%; height:100%; overflow:visible }
.target { cursor:crosshair; touch-action:pan-y }
.focus { position:absolute; top:0; bottom:0; pointer-events:none }
.focus.visible { border-left:1px dashed #849bc9 }
.focus i,.single { position:absolute; width:10px; height:10px; border:2px solid #fff; transform:translate(-50%,-50%); box-shadow:0 0 0 1px #142f261a }
.first .focus i { width:12px; height:12px; box-shadow:0 0 0 5px #2369e91a }
.tip { pointer-events:none; position:absolute; top:6px; z-index:1; width:max-content; max-width:100%; min-width:134px; padding:8px 11px; transform:translateX(10px); font-size:12px; color:#f6fbfb; background:#132343f5; border-radius:8px; box-shadow:0 3px 12px #102b5626 }
.tip.flip { transform:translateX(calc(-100% - 10px)) }
.tip div { gap:6px; line-height:22px }
.tip div:first-child { color:#b7c9e9; margin-bottom:3px }
.tip span,.tip b { margin-left:auto; font-weight:500; overflow-wrap:anywhere }
@container (width < 420px) {
  .key { gap:8px }
  .key small { display:none }
  .tip, .tip.flip { left:50% !important; transform:translateX(-50%) }
  .switcher button { padding:0 8px }
}
@container (width < 380px) {
  .switcher { order:3; width:100% }
  .switcher button { flex:1 }
}
</style>
