<script setup lang="ts">
import { computed, ref, useId } from 'vue'
import { Activity, ChevronDown } from 'lucide-vue-next'
import type { GatewayMetrics } from './types'
import { bytes, compact, count, curves, precise } from './components/overview/display'

const props = defineProps<{ series: GatewayMetrics['series'] }>()
const fields = {
  请求量: [{ field: 'requests', name: '请求', color: '#2667ef' }, { field: 'errors', name: '错误', color: '#e98438' }],
  流量: [{ field: 'bytesIn', name: '入站', color: '#745be1' }, { field: 'bytesOut', name: '出站', color: '#2271f8' }],
  延迟: [{ field: 'p95Ms', name: 'P95 峰值', color: '#775adb' }],
} as const
const kind = ref<keyof typeof fields>('请求量')
const minutes = ref(60)
const hover = ref<number | null>(null)
const gradient = useId()
const points = computed(() => props.series.slice(-minutes.value))
const last = computed(() => points.value.length - 1)
const selected = computed(() => Math.min(last.value, hover.value ?? last.value))
const columns = computed(() => fields[kind.value].map(c => {
  const values = points.value.map(p => c.field === 'p95Ms' && !p.requests ? null : p[c.field] ?? null)
  return { ...c, values, total: values.reduce<number>((a, b) => a + (b ?? 0), 0) }
}))
const peak = computed(() => Math.max(0, ...columns.value.flatMap(c => c.values.map(n => n ?? 0))))
const hasSamples = computed(() => peak.value > 0 || (kind.value === '延迟' && columns.value[0]?.values.some(n => n != null)))

// Four equal intervals. Only latency has fractional units.
const step = computed(() => {
  const target = Math.max(kind.value === '延迟' ? .01 : 1, peak.value / 4)
  const unit = 10 ** Math.floor(Math.log10(target))
  return ([1, 1.25, 1.5, 2, 2.5, 3, 4, 5, 6, 8, 10].find(n => n * unit >= target && (kind.value === '延迟' || Number.isInteger(n * unit))) ?? 10) * unit
})
const x = (i: number) => last.value ? 100 * i / last.value : 50
const y = (n: number) => 100 - 25 * n / step.value
const lines = computed(() => columns.value.map(c => ({
  ...c,
  paths: c.total || c.field === 'p95Ms' ? curves(c.values, 4 * step.value) : [],
  current: c.values[selected.value] ?? null,
})))
const ticks = computed(() => {
  const intervals = Math.min(last.value, 6)
  return Array.from({ length: intervals + 1 }, (_, i) => Math.round(i * last.value / (intervals || 1)))
})
const timeFormat = new Intl.DateTimeFormat('zh-CN', { hour: '2-digit', minute: '2-digit', hourCycle: 'h23' })
function clock(i: number) {
  const value = Date.parse(points.value[i]?.time ?? '')
  return Number.isFinite(value) ? timeFormat.format(value) : '—'
}
function format(n: number | null, exact = false) {
  if (n === null) return '—'
  if (kind.value === '延迟') return precise(n) + ' ms'
  if (kind.value === '流量') return exact ? count(n) + ' B' : bytes(n)
  return exact ? count(n) + ' 次' : compact(n)
}
function track(event: PointerEvent) {
  const rect = (event.currentTarget as HTMLElement).getBoundingClientRect()
  const ratio = (event.clientX - rect.left) / rect.width
  hover.value = Math.round(Math.min(1, Math.max(0, ratio)) * last.value)
}
function leave(event: PointerEvent) {
  // Taps fire pointerleave immediately. Keep the selected sample until blur.
  if (event.pointerType !== 'touch') hover.value = null
}
function move(delta: number) {
  hover.value = Math.min(last.value, Math.max(0, selected.value + delta))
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
        <select v-model="minutes" aria-label="趋势时间范围" @change="hover = null">
          <option v-for="n in [15, 30, 60]" :key="n" :value="n">近 {{ n }} 分钟</option>
        </select>
        <ChevronDown :size="13" />
      </label>
    </div>
    <div class="key">
      <span v-for="line in lines" :key="line.field">
        <i :style="{ background: line.color }" />{{ line.name }}
        <strong>{{ !points.length ? '—' : line.field === 'p95Ms' ? format(hasSamples ? peak : null) : format(line.total) }}</strong>
      </span>
      <small>{{ points.length && points.length < minutes ? '启动至今 · ' + points.length + ' 个采样点' : '每分钟采样' }}</small>
    </div>
    <div class="plot" :class="{ wide: kind !== '请求量', first: points.length === 1 }">
      <div v-for="n in 5" :key="n" class="grid" :style="{ top: (n - 1) * 25 + '%' }">
        <span>{{ format((5 - n) * step) }}</span>
      </div>
      <div v-for="(idx, i) in ticks" :key="idx" class="tick" :style="{ left: x(idx) + '%' }"
           :class="{ minor: i % 2 && i !== ticks.length - 1, middle: i && i !== ticks.length - 1 }">
        {{ clock(idx) }}
      </div>
      <div v-if="!hasSamples" class="empty">
        <Activity :size="18" aria-hidden="true" />{{ !points.length || kind === '延迟' ? '暂无采样数据' : kind === '流量' ? '暂无流量' : '暂无请求' }}
      </div>
      <template v-else>
        <svg viewBox="0 0 100 100" preserveAspectRatio="none" aria-hidden="true">
          <g v-for="line in lines" :key="line.field">
            <defs>
              <linearGradient :id="gradient + line.field" x1="0" y1="0" x2="0" y2="100" gradientUnits="userSpaceOnUse">
                <stop offset="0" :stop-color="line.color" stop-opacity=".31" />
                <stop offset="1" :stop-color="line.color" stop-opacity=".02" />
              </linearGradient>
            </defs>
            <g v-for="(segment, j) in line.paths" :key="j">
              <path :d="segment.area" :fill="'url(#' + gradient + line.field + ')'" />
              <path :d="segment.line" fill="none" :stroke="line.color" stroke-width="2" vector-effect="non-scaling-stroke" />
            </g>
          </g>
        </svg>
        <template v-for="line in lines" :key="line.field">
          <template v-for="(segment, j) in line.paths" :key="j">
            <i v-if="segment.dot" class="single" :style="{ ...segment.dot, background: line.color }" />
          </template>
        </template>
        <div class="target" tabindex="0" role="slider" aria-label="按分钟查看流量"
             :aria-valuemin="0" :aria-valuemax="last" :aria-valuenow="selected" :aria-valuetext="description"
             @pointermove="track" @pointerdown="track" @pointerleave="leave" @blur="hover = null"
             @focus="hover ??= last" @keydown.left.prevent="move(-1)" @keydown.right.prevent="move(1)"
             @keydown.home.prevent="hover = 0" @keydown.end.prevent="hover = last" @keydown.esc="hover = null">
          <div class="focus" :class="{ visible: hover !== null }" :style="{ left: x(selected) + '%' }">
            <template v-for="line in lines" :key="line.field">
              <i v-if="line.paths.length && line.current !== null" :style="{ background: line.color, top: y(line.current) + '%' }" />
            </template>
          </div>
          <div v-if="hover !== null" class="tip" :style="{ left: x(selected) + '%' }" :class="{ flip: x(selected) > 50 }">
            <div>{{ clock(selected) }} <span v-if="selected === last">本分钟</span></div>
            <div v-for="line in lines" :key="line.field">
              <i :style="{ background: line.color }" />{{ line.field === 'p95Ms' ? 'P95' : line.name }}<b>{{ format(line.current, true) }}</b>
            </div>
          </div>
        </div>
      </template>
    </div>
  </section>
</template>

<style scoped>
.traffic { min-height:322px; min-width:0; padding:18px 20px 16px; container-type:inline-size; display:flex; flex-direction:column; font-variant-numeric:tabular-nums }
.top,.switcher,.key,.key span,.tip div,.empty { display:flex; align-items:center }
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
.key span { gap:6px }
.key strong { color:var(--text); font-weight:600 }
.key small { margin-left:auto; font-size:12px }
.traffic i { display:block; border-radius:50%; width:7px; height:7px; flex:none }
.plot { position:relative; flex:1; margin:22px 16px 27px 45px; color:var(--muted); font-size:11px }
.plot.wide { margin-left:66px }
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
  .tick.minor { display:none }
  .key { gap:8px }
  .key small { display:none }
  .tip, .tip.flip { left:50% !important; transform:translateX(-50%) }
  .switcher button { padding:0 8px }
}
@container (width < 327px) {
  .switcher { order:3; width:100% }
  .switcher button { flex:1 }
  .plot:not(.wide) { margin-left:34px }
}
@container (width < 270px) { .tick.middle { display:none } }
</style>
