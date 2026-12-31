<script setup lang="ts">
import { computed, ref } from 'vue'
import { ChevronDown, GitFork } from 'lucide-vue-next'
import type { Config, LogEntry } from '../../types'
import { percent } from './display'
import { rollouts, type LogScope } from './logFilter'

const props = defineProps<{ published:Config; revision:number; logs:LogEntry[] }>()
const emit = defineEmits<{ logs:[scope:LogScope] }>()
const selected = ref('')
const routes = computed(() => props.published.routes.filter(r => r.canaryServiceId))
const groups = computed(() => routes.value.length ? rollouts(props.logs,routes.value,props.revision) : [])
const current = computed(() => groups.value.find(group => group.route === selected.value) ?? groups.value[0])
const lanes = computed(() => current.value ? [
  {...current.value.primary,name:'主服务',planned:100-current.value.planned},
  {...current.value.canary,name:'灰度',planned:current.value.planned},
] : [])
function inspect(service:string, status='all') {
  emit('logs',{service,status,route:current.value.route,revision:String(props.revision),withUpstream:true})
}
</script>

<template>
  <section v-if="current" class="panel rollout" aria-label="灰度流量">
    <header>
      <h2><GitFork :size="16" />灰度流量</h2>
      <label v-if="groups.length > 1">
        <select :value="current.route" aria-label="查看灰度路由" @change="selected=($event.target as HTMLSelectElement).value">
          <option v-for="item in groups" :key="item.route" :value="item.route">{{ item.route }}</option>
        </select>
        <ChevronDown :size="13" />
      </label>
      <b v-else :title="current.route">{{ current.route }}</b>
      <span>v{{ revision }} · 最近 100 条日志中有上游地址的 {{ current.total }} 条</span>
    </header>
    <div class="split-bar" aria-hidden="true">
      <i :style="{width:100 * current.primary.requests / current.total + '%'}" />
      <i :style="{width:100 * current.canary.requests / current.total + '%'}" />
      <em :style="{left:(100 - current.planned) + '%'}" />
    </div>
    <div class="lanes">
      <div v-for="lane in lanes" :key="lane.service" class="lane">
        <span class="bullet" />
        <div class="name">
          <button :disabled="!lane.requests" :title="'查看 ' + lane.service + ' 的最近日志'" @click="inspect(lane.service)">{{ lane.service }}</button>
          <span>{{ lane.name }} · 目标 {{ lane.planned }}%</span>
        </div>
        <strong>{{ percent(lane.requests,current.total) }}</strong>
        <div class="numbers">
          <span>{{ lane.requests }} 条</span>
          <button v-if="lane.errors" :aria-label="'查看 ' + lane.service + ' 灰度对照中的错误日志'" @click="inspect(lane.service,'error')">{{ lane.errors }} 错误</button>
          <span v-else>{{ lane.requests ? '无错误' : '暂无样本' }}</span>
        </div>
      </div>
    </div>
  </section>
</template>

<style scoped>
.rollout { container:rollout / inline-size; padding:16px 20px 18px; --canary:#8972df; font-variant-numeric:tabular-nums }
header,h2,.lane,.split-bar { display:flex; align-items:center }
header,h2 { gap:9px }
header { flex-wrap:wrap; font-size:12px; color:var(--muted) }
h2 { font-size:15px; color:var(--text); margin-right:4px }
h2 svg { color:var(--blue) }
header > span { margin-left:auto }
header b,header label { min-width:0; max-width:44%; position:relative }
header b,.name button { display:block; overflow:hidden; text-overflow:ellipsis; white-space:nowrap }
header b { background:var(--soft); border-radius:6px; color:var(--navy); padding:3px 8px; font-weight:500 }
label svg { pointer-events:none; position:absolute; right:7px; top:8px }
select { appearance:none; height:29px; padding:0 24px 0 9px; color:var(--text); text-overflow:ellipsis }
.split-bar { margin:17px 0 14px; position:relative }
.split-bar i { height:8px; border-radius:6px 0 0 6px; background:linear-gradient(90deg,#71a7ff,#346ff1) }
.split-bar i+i { border-radius:0 6px 6px 0; background:var(--canary) }
.split-bar em { position:absolute; border-radius:4px; width:3px; margin-left:-1.5px; height:14px; background:var(--navy); box-shadow:0 0 0 2px white }
.lanes { display:grid; grid-template-columns:repeat(2,minmax(0,1fr)) }
.lane { gap:12px; padding-right:22px; font-size:12px; color:var(--muted) }
.lane+.lane { border-left:1px solid var(--line); padding:0 0 0 22px }
.bullet { width:8px; height:8px; border-radius:50%; background:var(--blue); flex:none }
.lane+.lane .bullet { background:var(--canary) }
.name { min-width:0; margin-right:auto }
.name button { max-width:100%; font-weight:600; font-size:14px; color:var(--text); text-align:left }
.name button:hover:enabled { color:var(--blue) }
.lane strong { color:var(--text); font-size:20px; letter-spacing:-.02em }
.numbers { display:grid; justify-items:end; white-space:nowrap; min-width:54px }
.numbers button { color:var(--danger); font-weight:550 }
button:hover:enabled { text-decoration:underline; text-underline-offset:3px }
@container rollout (max-width:700px) {
  .lanes { grid-template-columns:minmax(0,1fr) }
  .lane { padding:0; gap:8px }
  .lane+.lane { padding:10px 0 0; margin-top:10px; border-left:0; border-top:1px solid var(--subline) }
  header > span { margin:0; width:100% }
  .lane strong { font-size:16px }
}
</style>
