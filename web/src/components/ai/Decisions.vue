<script setup lang="ts">
import { computed, inject, ref } from 'vue'
import { ArrowRight, ChevronRight, ScanSearch } from 'lucide-vue-next'
import type { AiDecision } from '../../types'
import { decisionLabel } from './diagnostics'
import { requestNavigation } from '../overview/requestFocus'

const props = defineProps<{rows:AiDecision[]}>()
const requests = inject(requestNavigation)
const opened = ref(false)
const query = ref('')
const request = ref('')
const matches = computed(() => {
  const q = query.value.trim().toLowerCase()
  return q ? props.rows.filter(r => r.requestId.toLowerCase().includes(q)) : props.rows
})
const current = computed(() => request.value
  ? matches.value.find(r => r.requestId === request.value)
  : matches.value[0])
</script>

<template>
  <details class="panel decisions" @toggle="opened=($event.target as HTMLDetailsElement).open">
    <summary><ScanSearch :size="16"/>最近调度<span>{{ rows.length }} 条请求记录</span><ChevronRight :size="16"/></summary>
    <div v-if="opened" class="body">
      <div class="tools">
        <input v-model="query" type="search" aria-label="按请求 ID 筛选调度" placeholder="输入请求 ID" maxlength="64" autocomplete="off" @input="request=''">
        <select v-model="request" aria-label="选择调度记录" :disabled="!matches.length && !request">
          <option value="">跟随最新记录</option>
          <option v-for="row in matches" :key="row.requestId" :value="row.requestId">{{ row.route }} · {{ row.requestId }}</option>
        </select>
      </div>
      <template v-if="current">
        <p class="identity">
          v{{ current.revision }} · {{ current.route }}<code>{{ current.requestId }}</code>
          <button v-if="requests" type="button" @click="requests.open(current)">诊断请求 <ArrowRight :size="13"/></button>
        </p>
        <ol aria-label="部署选择经过">
          <li v-for="(event,index) in current.events" :key="index">
            <b>{{ event.id }}</b>
            <span :class="{ok:event.reason==='provider_response' && event.status!=null && event.status>=200 && event.status<300}">
              {{ decisionLabel(event) }}
            </span>
          </li>
        </ol>
        <p v-if="current.omitted">另有 {{ current.omitted }} 个候选记录已省略。</p>
        <p>仅保留启用请求 ID 的最近 64 条记录。上游状态来自响应头，流是否完整请在访问日志中核对。</p>
      </template>
      <p v-else-if="request">所选记录已移出窗口。<button @click="request=''">查看最新记录</button></p>
      <p v-else>当前窗口没有匹配的请求 ID。</p>
    </div>
  </details>
</template>

<style scoped>
.decisions { padding:16px 20px;min-width:0 }
summary,.tools,.identity,li { display:flex;align-items:center;gap:9px }
summary { font-size:15px;font-weight:600;cursor:pointer }
summary::-webkit-details-marker { display:none }
summary svg,button { color:var(--blue) }
summary span,p { color:var(--muted);font-size:12px;font-weight:400 }
summary span { margin-left:auto }
[open] summary svg:last-child { transform:rotate(90deg) }
.body { display:grid;grid-template-columns:minmax(0,1fr);gap:12px;padding-top:14px }
.tools { display:grid;grid-template-columns:minmax(155px,1fr) minmax(0,2fr) }
input,select { font-size:13px;text-overflow:ellipsis }
.identity { flex-wrap:wrap;overflow-wrap:anywhere;color:#314568 }
.identity button { margin-left:auto;gap:5px;min-height:30px;font-weight:550 }
.identity button:hover { text-decoration:underline;text-underline-offset:3px }
code { padding:2px 6px;border-radius:5px;background:var(--hover) }
ol { display:flex;flex-wrap:wrap;align-items:stretch;gap:9px;list-style:none;margin:0;padding:0;counter-reset:step }
li { counter-increment:step;flex-wrap:wrap;border:1px solid var(--subline);border-radius:8px;padding:9px 10px;font-size:12px }
li::before { content:counter(step);background:var(--soft);color:var(--blue);width:20px;border-radius:50%;text-align:center }
b { overflow-wrap:anywhere }
li span { color:#97570d }
li .ok { color:var(--blue) }
@container (max-width:600px) {
  .decisions { padding:14px }
  .tools { grid-template-columns:minmax(0,1fr) }
  ol { display:grid;grid-template-columns:minmax(0,1fr) }
  li span { margin-left:auto }
}
</style>
