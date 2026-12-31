<script setup lang="ts">
import { computed, shallowRef, watch } from 'vue'
import { ArrowRight, ChevronDown, Network } from 'lucide-vue-next'
import type { GatewayMetrics } from '../../types'
import { count, percent, precise } from './display'
import type { LogScope } from './logFilter'
import { samplePools, poolWindow, type PoolSample } from './poolPressure'

const props = defineProps<{metrics:GatewayMetrics}>()
const emit = defineEmits<{ logs:[scope:LogScope] }>()
const p = computed(() => props.metrics.upstreamPools)
const history = shallowRef<PoolSample[]>([])
watch(() => props.metrics, m => { history.value = samplePools(history.value, m) }, {immediate:true})
const range = computed(() => poolWindow(history.value))
const reserved = computed(() => p.value ? p.value.reserveCapacity - p.value.reserveInUse : 0)
</script>

<template>
  <section v-if="p && p.created" class="panel pools" aria-label="回源连接池">
    <header>
      <h2><Network :size="16"/>回源连接池</h2>
      <span v-if="range">近 {{ count(range.elapsed) }} 秒</span>
      <span v-else>等待下一次采样</span>
      <span v-if="range?.evicted" class="badge warn">有池键淘汰</span>
      <span v-else-if="range" class="badge ok">未见淘汰</span>
    </header>
    <div class="statistics">
      <article>
        <span>已注册池键 <em>{{ percent(p.registered,p.capacity) }}</em></span>
        <div class="reading"><b>{{ count(p.registered) }}</b> / {{ count(p.capacity) }}</div>
        <div class="track" aria-hidden="true"><i :style="{width:100*p.registered/p.capacity+'%'}"/></div>
        <small>涉及 {{ count(p.reactors) }} 个 I/O 运行时</small>
      </article>
      <article>
        <span>共享空闲名额 <em v-if="p.reserveCapacity">明文 HTTP/1.1</em></span>
        <template v-if="p.reserveCapacity">
          <div class="reading"><b>{{ count(reserved) }}</b> / {{ count(p.reserveCapacity) }} 剩余</div>
          <div class="track" aria-hidden="true"><i class="available" :style="{width:100*reserved/p.reserveCapacity+'%'}"/></div>
        </template>
        <div v-else class="disabled">未启用</div>
        <small>每池基础空闲上限 {{ count(p.idleLimit) }}</small>
      </article>
      <article>
        <span>池键淘汰速率</span>
        <div class="reading" :class="{amber:range?.evicted}">
          <b>{{ precise(range?.rate) }}</b> 次/分
          <svg v-if="range" viewBox="0 0 100 100" preserveAspectRatio="none" role="img"
               :aria-label="'近 '+range.elapsed+' 秒各采样间隔峰值 '+precise(range.peak)+' 次/分'">
            <title>各间隔的淘汰速率 · 峰值 {{ precise(range.peak) }} 次/分</title>
            <g v-for="bar in range.bars" :key="bar.x">
              <rect :x="bar.x" :width="bar.width" :y="100-.89*bar.height" :height=".89*bar.height"
                    fill="currentColor" fill-opacity=".14"/>
              <line :x1="bar.x" :x2="bar.x+bar.width" :y1="100-.89*bar.height" :y2="100-.89*bar.height"
                    stroke="currentColor" stroke-width="1.6" vector-effect="non-scaling-stroke"/>
            </g>
          </svg>
        </div>
        <small v-if="range">窗口内新增 {{ count(range.created) }}，淘汰 {{ count(range.evicted) }}</small>
        <small v-else>累计新增 {{ count(p.created) }}，淘汰 {{ count(p.evicted) }}</small>
      </article>
    </div>
    <footer>
      <details>
        <summary>判读建议 <ChevronDown :size="14"/></summary>
        <p v-if="range?.evicted">观察淘汰是否持续，核对目标数量和工作线程分布。结合回源新建连接数、P99 和文件描述符余量，评估调整 GATEPINE_POOL_KEYS 的收益。</p>
        <p v-else-if="range">本窗口内没有池键淘汰。若回源仍频繁建连，可对照后端空闲超时与各池的空闲上限。</p>
        <p v-else>等待进程运行满下一秒并刷新指标，即可查看淘汰速率。</p>
        <p>同一目标可能按协议和运行时分到多个池，每个池可容纳多条连接。速率按近 5 分钟内最多 64 次采样折算。显式设置 GATEPINE_POOL_IDLE 会关闭共享余量。</p>
      </details>
      <button @click="emit('logs',{status:'error',withUpstream:true})">有上游地址的错误 <ArrowRight :size="13"/></button>
    </footer>
  </section>
</template>

<style scoped>
.pools { container:pools / inline-size; color:var(--muted); font-size:12px }
header,h2,article > span,.reading,summary { display:flex; align-items:center; gap:7px }
header { flex-wrap:wrap; padding:16px 20px 0; gap:8px 12px }
h2 { font-size:15px; color:var(--text) }
h2 svg,footer button,summary { color:var(--blue) }
.badge { margin-left:auto }
.statistics { display:grid; grid-template-columns:repeat(3,minmax(0,1fr)); padding:18px 0 }
article { padding:0 20px; min-width:0; overflow-wrap:anywhere }
article + article { border-left:1px solid var(--subline) }
article > span { justify-content:space-between; flex-wrap:wrap; gap:0 4px; font-size:13px }
em,small { font-size:12px; font-style:normal }
em { color:#45608d }
.reading { margin:2px 0 5px; align-items:baseline; flex-wrap:wrap; gap:0 6px }
.reading b,.disabled { font-size:21px; color:var(--text); font-weight:600; letter-spacing:-.025em }
.disabled { min-height:52px; display:flex; align-items:center; font-size:16px; color:var(--muted) }
.track { height:5px; background:var(--subline); border-radius:5px; margin-bottom:8px; overflow:hidden }
i { display:block; height:100%; background:linear-gradient(90deg,#73aaff,#2b6aea); border-radius:inherit }
.available { background:linear-gradient(90deg,#4ad0c1,#139d98) }
article:last-child .reading { margin-bottom:18px }
.reading svg { height:25px; flex:1; min-width:32px; margin-left:8px; border-bottom:1px solid var(--line); color:#81abf5 }
.amber b { color:#98570f }
.amber svg { color:#edaf50 }
footer { position:relative; border-top:1px solid var(--subline); padding:11px 20px }
summary { width:fit-content; gap:4px; list-style:none; cursor:pointer; font-weight:550 }
summary::-webkit-details-marker { display:none }
summary:focus-visible { outline:2px solid var(--blue); outline-offset:3px }
details[open] svg { transform:rotate(180deg) }
footer p { margin:7px 0; line-height:1.7; overflow-wrap:anywhere }
footer button { position:absolute; top:11px; right:20px; gap:4px; font-weight:550 }
footer button:hover,summary:hover { text-decoration:underline; text-underline-offset:3px }
@container pools (width < 760px) {
  footer,article,header { padding-inline:14px }
  footer button { right:14px }
  article > span { font-size:12px }
  em { display:none }
}
@container pools (width < 560px) {
  .statistics { grid-template-columns:repeat(2,minmax(0,1fr)); padding-block:14px }
  .reading b { font-size:18px }
  .disabled { min-height:47px }
  article:last-child { grid-column:1/-1; margin-top:13px; border-left:none }
  article:last-child .reading { margin-bottom:3px }
  small { font-size:11.5px }
  header { gap:6px }
}
@container pools (width < 300px) {
  .statistics { grid-template-columns:minmax(0,1fr); gap:13px }
  article + article { border-left:none }
  article:last-child { margin:0 }
  footer button { position:static; margin-top:8px }
}
</style>
