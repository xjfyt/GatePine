<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, useId } from 'vue'
import { ChevronLeft, ChevronRight } from 'lucide-vue-next'
import { axisStep, minuteTicks, position, sampleAt } from './chart'
import { bytes, compact, count, curves, sessionDuration } from './display'
import { coverage, hourlyPlot, kinds, selection, spans, utc, type Hour, type HourField, type HourView, type summarize } from './Hourly'

const props = defineProps<{rows:Hour[];totals:ReturnType<typeof summarize>}>()
const kind = ref<HourView>('请求量')
const single = ref<HourField>()
function show(label:HourView) {
  if (label === kind.value) return
  kind.value = label
  single.value = undefined
}
const selectedTime = ref<string>()
const selected = computed(() => selection(props.rows,selectedTime.value))
const current = computed(() => props.rows[selected.value])
const data = computed(() => hourlyPlot(props.rows,kind.value,single.value))
const step = computed(() => axisStep(data.value.peak,kind.value==='HTTP 延迟'))
const lines = computed(() => data.value.values.map(line => curves(line,4*step.value)))
const coverageRuns = computed(() => spans(props.rows))
const hasData = computed(() => kind.value!=='HTTP 延迟' || props.totals.httpSamples>0)
const last = computed(() => props.rows.length-1)
const x = (i:number) => position(i,props.rows.length,false) + '%'
const gradient = useId()

function format(n:number|null|undefined, exact = false) {
  if (n == null) return '—'
  if (kind.value==='流量') return exact ? count(n)+' B' : bytes(n)
  if (kind.value==='HTTP 延迟') return sessionDuration(n,1)
  return n>=100000 && !exact ? compact(n) : count(n)
}
const legend = computed(() => kinds[kind.value].map(([field,name,color]) => ({
  field,name,color,value:format(current.value.summary?.[field],true),
})))
const stamp = computed(() => utc(current.value.time) + ' UTC')
const detail = computed(() => {
  const row = current.value
  const prefix = selected.value===last.value ? '当前小时 · ' : ''
  if (!row.summary) return prefix+'缺口 · 该小时没有观察数据'
  const text = prefix+coverage[row.state] + ' · 观察 ' + row.observedMinutes + ' 分钟，完整 ' + row.completeMinutes + ' 分钟'
  if (kind.value !== 'HTTP 延迟') return text
  const {httpSamples,httpAvgMs} = row.summary
  return text+(httpSamples ? ' · HTTP '+count(httpSamples)+' 次，平均 '+sessionDuration(httpAvgMs!,httpSamples) : ' · 无 HTTP 样本')
})
const reading = computed(() => [stamp.value,detail.value,...legend.value
  .filter(item => !single.value || item.field === single.value).map(l => l.name+' '+l.value)].join('，'))
function choose(i:number) {
  selectedTime.value = props.rows[Math.max(0,Math.min(i,last.value))].time
}
function point(event:PointerEvent) {
  const rect = (event.currentTarget as HTMLElement).getBoundingClientRect()
  choose(sampleAt((event.clientX-rect.left)/rect.width,props.rows.length,false))
}

const plot = ref<HTMLElement>()
const width = ref(320)
let observer: ResizeObserver | undefined
onMounted(() => {
  observer = new ResizeObserver(([entry]) => { width.value = entry.contentRect.width })
  observer.observe(plot.value!)
})
onBeforeUnmount(() => observer?.disconnect())
const ticks = computed(() => minuteTicks(props.rows.length,width.value/2,false))
</script>

<template>
  <section class="panel trend" aria-label="小时趋势">
    <header>
      <h2>小时趋势</h2>
      <div class="switch" role="group" aria-label="历史指标">
        <button v-for="(_,label) in kinds" :key="label" :aria-pressed="label===kind" @click="show(label)">{{ label }}</button>
      </div>
    </header>
    <div class="reading">
      <div class="pick">
        <button aria-label="上一小时" :disabled="selected===0" @click="choose(selected-1)"><ChevronLeft :size="16"/></button>
        <b>{{ stamp }}</b>
        <button aria-label="下一小时" :disabled="selected===last" @click="choose(selected+1)"><ChevronRight :size="16"/></button>
      </div>
      <div class="legend" role="group" aria-label="历史序列">
        <button :aria-pressed="!single" :disabled="!hasData" @click="single=undefined">对比</button>
        <button v-for="item in legend" :key="item.field" :aria-label="'只看'+item.name" :title="'只看'+item.name"
                :aria-pressed="single===item.field" :disabled="!hasData" @click="single=item.field">
          <i :style="{background:item.color}"/>{{ item.name }}<b>{{ item.value }}</b>
        </button>
      </div>
    </div>
    <div class="detail" :class="current.state">{{ detail }}</div>
    <div ref="plot" class="plot">
      <div v-for="n in 5" :key="n" class="rule" :style="{top:25*(n-1)+'%'}">
        <span v-if="hasData">{{ format((5-n)*step) }}</span>
      </div>
      <div v-if="!hasData" class="blank">暂无 HTTP 耗时样本</div>
      <svg v-else viewBox="0 0 100 100" preserveAspectRatio="none" aria-hidden="true">
        <defs>
          <linearGradient :id="gradient" x1="0" y1="0" x2="0" y2="100%">
            <stop :stop-color="data.fields[0][2]" stop-opacity=".17"/>
            <stop offset="1" :stop-color="data.fields[0][2]" stop-opacity=".02"/>
          </linearGradient>
        </defs>
        <g v-for="(line,i) in lines" :key="i">
          <g v-for="(segment,j) in line" :key="j">
            <path v-if="!i && !segment.dot" :d="segment.area" :fill="'url(#'+gradient+')'"/>
            <path v-if="!segment.dot" :d="segment.line" fill="none" :stroke="data.fields[i][2]"
                  stroke-width="2" vector-effect="non-scaling-stroke" :stroke-dasharray="i ? '4 3' : undefined"/>
          </g>
        </g>
      </svg>
      <template v-for="(line,i) in lines" :key="i">
        <template v-for="(segment,j) in line" :key="j">
          <i v-if="segment.dot" class="dot" :style="{...segment.dot, background:data.fields[i][2]}"/>
        </template>
      </template>
      <div class="bar" aria-hidden="true">
        <span v-for="(run,n) in coverageRuns" :key="n" :class="run.state" :style="{flex:run.width}"/>
      </div>
      <span v-for="idx in ticks" :key="idx" class="tick" :style="{left:x(idx)}">
        {{ utc(rows[idx].time).slice(5,10) }}<br/>{{ utc(rows[idx].time).slice(11) }}
      </span>
      <div tabindex="0" role="slider" aria-label="按 UTC 小时查看" class="cursor"
           aria-valuemin="1" :aria-valuemax="rows.length" :aria-valuenow="selected+1" :aria-valuetext="reading"
           @pointerdown="point" @pointermove="point" @keydown.left.prevent="choose(selected-1)"
           @keydown.right.prevent="choose(selected+1)" @keydown.down.prevent="choose(selected-1)"
           @keydown.up.prevent="choose(selected+1)" @keydown.home.prevent="choose(0)"
           @keydown.end.prevent="choose(last)" @keydown.page-up.prevent="choose(selected+24)"
           @keydown.page-down.prevent="choose(selected-24)">
        <div :style="{left:x(selected)}">
          <template v-for="(line,i) in data.values" :key="i">
            <i v-if="line[selected]!=null" class="dot"
               :style="{top:(100-25*line[selected]!/step)+'%', background:data.fields[i][2]}"/>
          </template>
        </div>
      </div>
    </div>
    <div class="coverage" aria-label="小时覆盖">
      <span v-for="(label,key) in coverage" :key="key"><i :class="key"/>{{ label }} {{ totals[key] }} 小时</span>
    </div>
  </section>
</template>

<style scoped>
.trend { padding:20px; min-width:0 }
header,.reading,.legend,.pick,.coverage,.coverage span,.switch { display:flex; align-items:center }
header,.reading { justify-content:space-between; gap:12px; flex-wrap:wrap }
h2 { color:var(--text); font-size:15px }
.switch { background:#f1f4fa; padding:3px; gap:2px; border-radius:9px }
.switch button { height:29px; font-weight:550; border-radius:7px; padding:0 12px }
button:hover { color:var(--blue) }
.switch [aria-pressed=true] { color:var(--blue); background:white; box-shadow:0 1px 4px #243e791e }
.reading { margin-top:18px }
.pick { gap:10px }
.pick button { width:28px; height:28px; border:1px solid var(--line); border-radius:7px }
.pick b,.legend b { color:var(--text); font-weight:600; overflow-wrap:anywhere }
.legend,.coverage { flex-wrap:wrap }
.legend { gap:5px; min-width:0 }
.legend button { min-width:0; min-height:32px; padding:4px 9px; gap:6px; border:1px solid var(--line); border-radius:8px }
.legend button:hover:enabled { background:var(--hover) }
.legend button[aria-pressed=true] { color:var(--blue); border-color:#bdd3ff; background:var(--soft); font-weight:550 }
.coverage span { gap:6px; min-width:0 }
.legend i,.coverage i,.dot { display:block; height:8px; width:8px; border-radius:50%; flex:none }
.detail { margin-top:7px }
.detail.partial { color:#925c13 }
.plot { position:relative; margin:26px 18px 66px 72px; height:clamp(160px,24cqi,250px); font-size:11px }
.rule { position:absolute; width:100%; border-top:1px dashed #e1e7f1 }
.rule span { position:absolute; right:calc(100% + 8px); transform:translateY(-50%); white-space:nowrap }
.plot > svg,.cursor { position:absolute; inset:0; width:100%; height:100%; overflow:visible }
.blank { position:absolute; top:50%; left:50%; transform:translate(-50%,-50%); padding:4px 6px; background:white; white-space:nowrap }
.dot { position:absolute; transform:translate(-50%,-50%); border:1px solid white }
.bar { position:absolute; top:calc(100% + 10px); width:100%; display:flex; height:5px; border-radius:3px; overflow:hidden }
.bar .complete,.coverage .complete { background:#4d89e4 }
.bar .partial,.coverage .partial { background:#e4a13c }
.bar .missing,.coverage .missing { background:repeating-linear-gradient(120deg,#e6eaf2,#e6eaf2 3px,#cad3e2 3px,#cad3e2 5px) }
.tick { position:absolute; top:calc(100% + 22px); transform:translateX(-50%); text-align:center; white-space:nowrap }
.cursor { cursor:crosshair; touch-action:pan-y }
.cursor > div { position:absolute; inset-block:0; border-left:1px dashed #8a9fc9; pointer-events:none }
.cursor .dot { width:11px; height:11px; border:2px solid white; box-shadow:0 1px 4px #14346036 }
.coverage { gap:8px 14px; font-size:12px }
@container overview (max-width:550px) {
  .trend { padding:15px }
  .pick,.switch { width:100%; justify-content:space-between }
  .switch button { flex:1; padding:0 5px; white-space:nowrap }
  .legend button { padding-inline:7px; gap:5px }
  .plot { margin-left:64px }
  .coverage { gap:6px 9px }
}
</style>
