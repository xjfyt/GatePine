<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { ArrowDownLeft, ArrowUpRight, Braces, ChevronDown, CircleAlert, Radio, Sparkles, Timer } from 'lucide-vue-next'
import type { GatewayMetrics, Service } from '../../types'
import { bytes, compact, count, percent, precise } from './display'
import { label, totalTokens } from './ranking'
import { durationRows, streamEnds } from '../ai/diagnostics'

const props = defineProps<{ llm: NonNullable<GatewayMetrics['llm']>; services: Service[] }>()
const choice = ref('')
const active = computed(() => props.llm.services.find(s => s.id === choice.value) ?? props.llm)
watch(active, row => { if (row === props.llm) choice.value = '' })
const notes = computed(() => new Map(props.services.map(s => [s.id, s.note?.trim()])))
const title = (id: string) => [label(id), notes.value.get(id)].filter(Boolean).join(' · ')
const number = (n: number) => n >= 1e8 ? compact(n) : count(n)
const total = computed(() => totalTokens(active.value))
const ends = computed(() => streamEnds(active.value))
const timings = computed(() => durationRows(active.value))
const showStreams = computed(() => active.value.activeStreams != null && Boolean(active.value.activeStreams || active.value.streams))
const latency = (ms?:number|null) => ms == null ? '—' : ms >= 1000 ? precise(ms / 1000) + ' s' : precise(ms) + ' ms'
const details = computed(() => {
  const m = active.value
  return [
    { name:'已结束请求', icon:Braces, text:number(m.requests), hint:count(m.requests) + ' 次请求' },
    { name:'已结束流', icon:Radio, text:number(m.streams), hint:count(m.streams) + ' 次 SSE 响应 · ' + percent(m.streams, m.requests) },
    { name:'错误数', icon:CircleAlert, text:number(m.errors), hint:count(m.errors) + ' 次错误 · ' + percent(m.errors, m.requests), warn:m.errors > 0 },
    { name:'平均首帧', icon:Timer, text:latency(m.firstByteMs), hint:'网关读到首个非空响应数据帧的平均耗时，可能包含心跳或角色信息。' },
    { name:'入站流量', icon:ArrowDownLeft, text:bytes(m.bytesIn), hint:count(m.bytesIn) + ' B' },
    { name:'出站流量', icon:ArrowUpRight, text:bytes(m.bytesOut), hint:count(m.bytesOut) + ' B' },
  ]
})
</script>

<template>
  <section class="panel llm" aria-label="LLM 推理统计">
    <header>
      <Sparkles :size="17" />
      <h2>LLM 推理</h2>
      <span>启动至今</span>
      <label v-if="llm.services.length">
        <select v-model="choice" aria-label="选择 LLM 服务" :title="choice ? title(choice) : '全部 LLM 服务'">
          <option value="">全部 LLM 服务</option>
          <option v-for="s in llm.services" :key="s.id" :value="s.id">{{ title(s.id) }}</option>
        </select>
        <ChevronDown :size="13" />
      </label>
    </header>
    <div class="stats">
      <article>
        <div class="caption">
          累计 Token
          <small v-if="active.requests" :title="count(active.usageSamples) + ' 次请求上报完整用量'">
            用量覆盖 {{ percent(active.usageSamples, active.requests) }}
          </small>
        </div>
        <template v-if="total !== null">
          <strong :title="count(total)">{{ number(total) }}</strong>
          <div class="bar" aria-hidden="true">
            <i v-if="total" :style="{ width: 100 * active.inputTokens / total + '%' }" />
            <i v-if="total" :style="{ width: 100 * active.outputTokens / total + '%' }" />
          </div>
          <div class="legend">
            <span :title="count(active.inputTokens)"><i />输入 <b>{{ number(active.inputTokens) }}</b></span>
            <span :title="count(active.outputTokens)"><i />输出 <b>{{ number(active.outputTokens) }}</b></span>
          </div>
        </template>
        <template v-else>
          <b class="unavailable">{{ active.requests ? '暂无完整用量' : '等待首条流结束' }}</b>
          <span>仅统计同时上报输入和输出 Token 的请求</span>
        </template>
        <p v-if="active.usageUnknown" class="missing">用量未知 {{ count(active.usageUnknown) }} 次，含取消与失败</p>
      </article>
      <div class="details">
        <div v-for="row in details" :key="row.name" :title="row.hint">
          <span><component :is="row.icon" :size="14" />{{ row.name }}</span>
          <b :class="{ warn:row.warn }">{{ row.text }}</b>
        </div>
      </div>
    </div>
    <div v-if="showStreams || timings.length" class="signals" :class="{dual:showStreams && timings.length}">
      <div v-if="showStreams">
        <div class="caption">
          <span v-if="active.activeStreams != null">活动流 <b>{{ count(active.activeStreams) }}</b></span>
          <span v-if="active.peakStreams != null">并发峰值 <b>{{ count(active.peakStreams) }}</b></span>
        </div>
        <template v-if="ends.length">
          <div class="bar" aria-hidden="true">
            <i v-for="row in ends" :key="row.label" :style="{width:row.width,background:row.color}"/>
          </div>
          <div class="legend">
            <span v-for="row in ends" :key="row.label">
              <i :style="{background:row.color}"/>{{ row.label }} <b>{{ number(row.count) }}</b>
            </span>
          </div>
          <p v-if="active.activeStreams">流量与用量按已结束请求统计。</p>
        </template>
        <p v-else>响应头已到达。流结束后更新流量、时延和用量。</p>
      </div>
      <div v-if="timings.length" class="timings">
        <div v-for="row in timings" :key="row.label" class="timing">
          <b>{{ row.label }} <small>{{ number(row.samples) }} 次</small></b>
          <span v-if="row.mean != null">平均 <b>{{ latency(row.mean) }}</b></span>
          <span>P50 <b>{{ latency(row.median) }}</b></span>
          <span>P95 <b>{{ latency(row.tail) }}</b></span>
        </div>
        <p v-if="active.firstContentSamples">首字取首个非空正文或工具参数增量。分位数为近似值。</p>
      </div>
    </div>
  </section>
</template>

<style scoped>
.llm { container:llm / inline-size; padding:16px 20px 20px; color:var(--muted); font-size:12px }
header,.caption,.legend,.legend span,.details span,.bar { display:flex; align-items:center }
header { margin-bottom:16px; gap:8px; flex-wrap:wrap }
header > svg { color:var(--blue) }
h2 { font-size:15px; color:var(--text) }
label { position:relative; margin-left:auto; max-width:min(46%,320px); min-width:0 }
select { width:auto; max-width:100%; height:31px; appearance:none; padding:0 26px 0 10px; text-overflow:ellipsis; border-color:var(--line); color:#364a6c }
label svg { position:absolute; top:9px; right:8px; pointer-events:none }
.stats { display:grid; grid-template-columns:minmax(0,1fr) minmax(0,1.65fr); gap:3%; align-items:center }
article { background:linear-gradient(115deg,#edf4ff,#f3f5ff); padding:16px 18px; border-radius:9px; color:#4d6184; min-height:132px }
.caption,.legend { justify-content:space-between; gap:4px 10px; flex-wrap:wrap }
small { color:var(--blue); font-size:11px }
strong { display:block; color:#14387f; font-size:25px; letter-spacing:-.02em; margin-top:2px }
.bar { height:7px; margin:9px 0; border-radius:5px; overflow:hidden; background:#dde6fa }
.bar i { height:100% }
i { background:#2969e8 }
.legend span { gap:5px }
.legend i { width:7px; height:7px; border-radius:50% }
.legend span + span i,.bar i + i { background:#8767e7 }
b { color:var(--text) }
.unavailable { display:block; margin:14px 0 6px; font-size:18px }
.details { display:grid; grid-template-columns:repeat(3,minmax(0,1fr)); gap:14px 2% }
.details span { gap:6px }
.details svg { color:#5573a8 }
.details b { display:block; font-size:17px; margin-top:4px; overflow-wrap:anywhere }
.warn { color:var(--danger) }
.signals { border-top:1px solid var(--subline);padding-top:15px;margin-top:16px;display:grid;gap:3%;align-items:center }
.signals.dual { grid-template-columns:minmax(0,1fr) minmax(0,1.65fr) }
.signals .caption b { font-size:15px }
.signals p,.missing { margin-top:7px;line-height:1.6 }
.missing { color:#8b5516 }
.timing { display:flex;gap:5px 14px;align-items:center;flex-wrap:wrap }
.timing + .timing { margin-top:6px }
.timing > b { margin-right:auto }
.timing small { color:var(--muted);font-weight:400;margin-left:3px }
.timing span { white-space:nowrap }
@container llm (width < 805px) {
  .stats { grid-template-columns:minmax(0,1fr) minmax(0,1.35fr) }
  article { padding-inline:14px }
  .details b { font-size:15px }
  .signals.dual { grid-template-columns:minmax(0,1fr);gap:15px }
}
@container llm (width < 655px) {
  .stats { grid-template-columns:minmax(0,1fr); gap:16px }
}
@container llm (width < 360px) {
  label { max-width:100%; width:100% }
  select { width:100% }
  .details { grid-template-columns:repeat(2,minmax(0,1fr)) }
  .timing > b { width:100% }
  .timing span { display:grid;gap:2px }
}
</style>
