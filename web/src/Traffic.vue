<script setup lang="ts">
import { computed, ref, useId } from 'vue'
import { Activity } from 'lucide-vue-next'

interface Bucket {
  time: string
  requests: number
  errors: number
  bytesIn: number
  bytesOut: number
}

const props = defineProps<{ series: Bucket[] }>()
const bytes = ref(false)
const hover = ref<number | null>(null)
const gradient = useId()
const points = computed(() => props.series.slice(-60))
const last = computed(() => points.value.length - 1)
const selected = computed(() => Math.min(last.value, hover.value ?? last.value))
const columns = computed(() => bytes.value
  ? [{ field: 'bytesIn', name: '入站', color: '#109773' }, { field: 'bytesOut', name: '出站', color: '#447ccd' }] as const
  : [{ field: 'requests', name: '请求', color: '#109773' }, { field: 'errors', name: '错误', color: '#d67846' }] as const)
const peak = computed(() => Math.max(0, ...columns.value.flatMap(c => points.value.map(p => p[c.field]))))

// Four equal intervals, whole request counts and no artificial samples.
const step = computed(() => {
  const target = Math.max(1, peak.value / 4)
  const unit = 10 ** Math.floor(Math.log10(target))
  return ([1, 2, 5, 10].find(n => n * unit >= target) ?? 10) * unit
})
const x = (i: number) => last.value ? 100 * i / last.value : 50
const y = (n: number) => 100 - 25 * n / step.value
const lines = computed(() => columns.value.map(c => {
  const values = points.value.map(p => p[c.field])
  return {
    ...c,
    total: values.reduce((a, b) => a + b, 0),
    path: values.map((n, i) => (i ? 'L' : 'M') + x(i) + ',' + y(n)).join(' '),
    current: values[selected.value] ?? 0,
  }
}))

const ticks = computed(() => {
  const intervals = Math.min(last.value, 6)
  return Array.from({ length: intervals + 1 }, (_, i) => Math.round(i * last.value / (intervals || 1)))
})
const timeFormat = new Intl.DateTimeFormat('zh-CN', { hour: '2-digit', minute: '2-digit', hourCycle: 'h23' })
function clock(i: number) {
  const value = Date.parse(points.value[i]?.time ?? '')
  return Number.isFinite(value) ? timeFormat.format(value) : '—'
}
const compact = new Intl.NumberFormat('zh-CN', { notation: 'compact', maximumFractionDigits: 1 })
function format(n: number, exact = false) {
  if (exact) return n.toLocaleString('zh-CN') + (bytes.value ? ' B' : ' 次')
  if (!bytes.value) return compact.format(n)
  const units = ['B', 'KiB', 'MiB', 'GiB', 'TiB', 'PiB']
  let i = 0
  while (n >= 1024 && i < units.length - 1) { n /= 1024; i++ }
  return Number(n.toFixed(1)) + ' ' + units[i]
}
function track(event: PointerEvent) {
  const rect = (event.currentTarget as HTMLElement).getBoundingClientRect()
  const ratio = (event.clientX - rect.left) / rect.width
  hover.value = Math.round(Math.min(1, Math.max(0, ratio)) * last.value)
}
function move(delta: number) {
  hover.value = Math.min(last.value, Math.max(0, selected.value + delta))
}
const description = computed(() => [clock(selected.value), ...lines.value.map(c => c.name + format(c.current, true))].join('，'))
</script>

<template>
  <section class="panel traffic" aria-label="近一小时流量趋势">
    <div class="top">
      <h2>流量趋势</h2>
      <div class="switcher" role="group" aria-label="图表指标">
        <button type="button" :aria-pressed="!bytes" @click="bytes = false">请求量</button>
        <button type="button" :aria-pressed="bytes" @click="bytes = true">流量</button>
      </div>
    </div>
    <div class="key">
      <span v-for="line in lines" :key="line.field">
        <i :style="{ background: line.color }" />{{ line.name }}
        <strong>{{ points.length ? format(line.total) : '—' }}</strong>
      </span>
      <small>近 60 分钟</small>
    </div>
    <div class="plot" :class="{ bytes }">
      <div v-for="n in [4, 3, 2, 1, 0]" :key="n" class="grid" :style="{ top: n * 25 + '%' }">
        <span v-if="peak">{{ format((4 - n) * step) }}</span>
      </div>
      <div v-for="(idx, i) in ticks" :key="idx" class="tick" :style="{ left: x(idx) + '%' }"
           :class="{ minor: i % 2 && i !== ticks.length - 1, middle: i && i !== ticks.length - 1 }">
        {{ clock(idx) }}
      </div>
      <div v-if="!peak" class="empty">
        <Activity :size="18" aria-hidden="true" />{{ points.length ? (bytes ? '暂无流量' : '暂无请求') : '暂无采样数据' }}
      </div>
      <template v-else>
        <svg viewBox="0 0 100 100" preserveAspectRatio="none" aria-hidden="true">
          <defs>
            <linearGradient :id="gradient" x1="0" y1="0" x2="0" y2="1">
              <stop offset="0" stop-color="#139978" stop-opacity=".19" />
              <stop offset="1" stop-color="#139978" stop-opacity=".015" />
            </linearGradient>
          </defs>
          <path v-if="last > 0" :d="lines[0]!.path + ' L100,100 L0,100 Z'" :fill="'url(#' + gradient + ')'" />
          <path v-for="line in lines" v-show="line.total" :key="line.field" :d="line.path"
                fill="none" :stroke="line.color" stroke-width="2" stroke-linejoin="round" vector-effect="non-scaling-stroke" />
        </svg>
        <div class="target" tabindex="0" role="slider" aria-label="按分钟查看流量"
             :aria-valuemin="0" :aria-valuemax="last" :aria-valuenow="selected" :aria-valuetext="description"
             @pointermove="track" @pointerdown="track" @pointerleave="hover = null" @blur="hover = null"
             @focus="hover ??= last" @keydown.left.prevent="move(-1)" @keydown.right.prevent="move(1)"
             @keydown.home.prevent="hover = 0" @keydown.end.prevent="hover = last" @keydown.esc="hover = null">
          <div class="focus" :class="{ visible: hover !== null }" :style="{ left: x(selected) + '%' }">
            <i v-for="line in lines" v-show="line.total" :key="line.field"
               :style="{ background: line.color, top: y(line.current) + '%' }" />
          </div>
          <div v-if="hover !== null" class="tip" :style="{ left: x(selected) + '%' }"
               :class="{ flip: x(selected) > 50 }">
            <div>{{ clock(selected) }} <span v-if="selected === last">本分钟</span></div>
            <div v-for="line in lines" :key="line.field">
              <i :style="{ background: line.color }" />{{ line.name }}<b>{{ format(line.current, true) }}</b>
            </div>
          </div>
        </div>
      </template>
    </div>
  </section>
</template>

<style scoped>
.traffic { height:310px; min-width:0; padding:18px 20px 16px; container-type:inline-size; display:flex; flex-direction:column; font-variant-numeric:tabular-nums }
.top,.switcher,.key,.key span,.tip div,.empty { display:flex; align-items:center }
.top { justify-content:space-between; gap:4px }
.top h2 { color:var(--text); font-size:15px; letter-spacing:.01em; font-weight:620 }
.switcher { border-radius:8px; background:#eff3f3; padding:3px; gap:2px }
.switcher button { color:var(--muted); border-radius:6px; height:25px; padding:0 11px; font-size:12px; font-weight:500 }
.switcher button[aria-pressed=true] { background:white; color:var(--green); box-shadow:0 1px 3px #273a3a1a,0 0 0 1px #253f3f08 }
.key { margin:15px 0 0; font-size:12px; gap:18px; flex-wrap:wrap; color:var(--muted) }
.key span { gap:6px }
.key strong { color:var(--text); font-weight:600 }
.key small { margin-left:auto; font-size:12px }
.traffic i { display:block; border-radius:50%; width:7px; height:7px; flex:none }
.plot { position:relative; flex:1; margin:22px 16px 27px 45px; color:var(--muted); font-size:11px }
.plot.bytes { margin-left:62px }
.grid { position:absolute; width:100%; border-top:1px dashed #e3eaea }
.grid span { position:absolute; right:calc(100% + 10px); transform:translateY(-50%); white-space:nowrap }
.tick { position:absolute; top:calc(100% + 11px); transform:translateX(-50%) }
.empty { gap:8px; position:absolute; top:50%; left:50%; transform:translate(-50%,-50%); padding:5px 10px; font-size:13px; background:white; white-space:nowrap }
.plot > svg,.target { position:absolute; inset:0; width:100%; height:100%; overflow:visible }
.target { cursor:crosshair; touch-action:pan-y }
.focus { position:absolute; top:0; bottom:0; pointer-events:none }
.focus.visible { border-left:1px dashed #738e86 }
.focus i { position:absolute; width:10px; height:10px; border:2px solid #fff; transform:translate(-50%,-50%); box-shadow:0 0 0 1px #142f261a }
.tip { pointer-events:none; position:absolute; top:6px; z-index:1; width:max-content; max-width:100%; min-width:134px; padding:8px 11px; transform:translateX(10px); font-size:12px; color:#f6fbfb; background:#172c2bf5; border-radius:8px; box-shadow:0 3px 12px #1c393526 }
.tip.flip { transform:translateX(calc(-100% - 10px)) }
.tip div { gap:6px; line-height:22px }
.tip div:first-child { color:#b2c5c2; margin-bottom:3px }
.tip span,.tip b { margin-left:auto; font-weight:500; overflow-wrap:anywhere }
@container (width < 420px) {
  .tick.minor { display:none }
  .key { gap:8px }
  .key small { font-size:11px }
  .tip, .tip.flip { left:50% !important; transform:translateX(-50%) }
}
@container (width < 295px) {
  .tick.middle,.key small { display:none }
  .switcher button { padding:0 8px }
  .plot { margin-left:34px }
}
</style>
