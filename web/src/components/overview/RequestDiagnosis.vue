<script setup lang="ts">
import { computed, ref } from 'vue'
import { Check, Copy, ScanSearch } from 'lucide-vue-next'
import type { AiDecision, LogEntry } from '../../types'
import Dialog from '../ops/Dialog.vue'
import { decisionLabel } from '../ai/diagnostics'
import { advice } from './diagnosis'
import { failed, grpcLabel, hasUpstream, reasonLabel, similarScope, version, type LogScope } from './logFilter'
import { label } from './ranking'

const props = defineProps<{
  row:LogEntry; side:string; time:string; duration:string; decision?:AiDecision
  routeNote?:string; serviceNote?:string; focused?:boolean
}>()
defineEmits<{ close:[]; scope:[scope:LogScope] }>()
const scope = computed(() => similarScope(props.row))
const fields = computed(() => [
  scope.value.revision && '版本', scope.value.route && '路由',
  scope.value.service && '服务', scope.value.reason && '原因',
  scope.value.grpcStatus && 'gRPC 状态',
].filter(Boolean).join('、'))
const copied = ref('')
const code = ref<HTMLElement>()
async function copy() {
  if (!props.row.requestId) return
  try {
    await navigator.clipboard.writeText(props.row.requestId)
    copied.value = '已复制'
  } catch {
    if (!code.value) return
    const range = document.createRange()
    range.selectNodeContents(code.value)
    const selection = window.getSelection()
    selection?.removeAllRanges()
    selection?.addRange(range)
    copied.value = '请手动复制'
  }
}
</script>

<template>
  <Dialog class="request-diagnosis" title="请求诊断" :icon="ScanSearch" :subtitle="time + ' · 本地时间'"
          :submit="fields ? '筛选同类记录' : undefined" @close="$emit('close')" @submit="$emit('scope',scope)">
    <div class="diagnosis">
      <div class="outcome" :class="{failure:row.status >= 500, warn:row.reason === 'aggregate_partial' || failed(row) && row.status < 500}">
        <h3>
          <strong>{{ row.status }}</strong> {{ reasonLabel(row.reason) || '未记录原因' }}
          <code v-if="row.reason">{{ row.reason }}</code>
        </h3>
        <p v-if="row.grpcStatus"><b>gRPC {{ grpcLabel(row.grpcStatus) }}</b> · {{ failed(row) ? '调用失败' : '调用成功' }}</p>
        <p>{{ advice(row) }}</p>
      </div>
      <dl>
        <div><dt>方法 / 协议</dt><dd>{{ row.method || '—' }}</dd></div>
        <div><dt>总耗时</dt><dd :title="row.durationMs + ' ms'">{{ duration }}</dd></div>
        <div><dt>选路版本</dt><dd>{{ version(row) ? 'v' + version(row) : '未记录' }}</dd></div>
        <div><dt>路由</dt><dd>{{ label(row.route) || '未记录' }}<span v-if="routeNote" class="note">{{ routeNote }}</span></dd></div>
        <div><dt>服务</dt><dd>{{ row.service || '未记录' }} <small v-if="side">{{ side }}</small><span v-if="serviceNote" class="note">{{ serviceNote }}</span></dd></div>
        <div><dt>上游地址</dt><dd>{{ hasUpstream(row) ? row.upstream : '未记录' }}</dd></div>
        <div class="identifier">
          <dt>请求 ID</dt>
          <dd v-if="row.requestId">
            <code ref="code">{{ row.requestId }}</code>
            <button type="button" @click="copy">
              <Check v-if="copied === '已复制'" :size="13"/><Copy v-else :size="13"/>
              <span aria-live="polite">{{ copied || '复制' }}</span>
            </button>
          </dd>
          <dd v-else>未记录</dd>
        </div>
      </dl>
      <template v-if="decision">
        <h3>模型调度</h3>
        <ol>
          <li v-for="(event,i) in decision.events" :key="i">
            <b>{{ event.id }}</b> · {{ decisionLabel(event) }}
          </li>
        </ol>
        <p v-if="decision.omitted">另有 {{ decision.omitted }} 个候选记录已省略。</p>
      </template>
      <p v-if="fields" class="hint">{{ focused ? '解除请求 ID 限制，再' : '在当前结果中' }}匹配相同的{{ fields }}。</p>
    </div>
  </Dialog>
</template>

<style scoped>
.request-diagnosis :deep(.ops-tip) { word-break:keep-all; text-wrap:balance }
.diagnosis { font-size:13px; color:var(--muted); overflow-wrap:anywhere; container:diagnosis / inline-size }
.outcome { padding:14px 16px; background:linear-gradient(120deg,#eef4ff,#f5f8ff); border:1px solid #e1eafa; border-radius:11px; color:#405378 }
.outcome.warn { background:#fff9ef; border-color:#faeacf }
.outcome.failure { background:#fff6f4; border-color:#fce1dc }
h3 { display:flex; align-items:center; column-gap:9px; flex-wrap:wrap; color:var(--text); font-size:14px }
strong { font-size:19px; color:var(--blue); letter-spacing:-.025em }
.warn strong { color:#9a590a }
.failure strong { color:var(--danger) }
code { color:var(--muted); font-size:12px; font-weight:450 }
p { line-height:1.7; margin-top:5px }
dl { display:grid; grid-template-columns:repeat(2,minmax(0,1fr)); gap:14px 20px; margin:16px 0 }
dt,.hint { font-size:12px }
dd { margin:2px 0 0; color:var(--text); font-size:14px; font-weight:550 }
small { color:var(--blue); font-weight:500 }
.note { display:block; font-size:12px; color:var(--muted); font-weight:450; margin-top:3px }
.identifier { grid-column:1 / -1 }
.identifier dd { display:flex; flex-wrap:wrap; align-items:center; gap:4px 8px }
.identifier code { color:var(--text); user-select:all }
.identifier button { color:var(--blue); font-size:12px; gap:4px }
ol { margin:6px 0 12px; padding-left:20px }
li { padding:2px 0 }
li b { color:var(--text) }
.hint { padding-top:12px; border-top:1px solid var(--subline) }
@container diagnosis (width < 360px) {
  .outcome { padding:12px }
  h3 code { width:100% }
  dl { gap:12px }
  dd { font-size:13px }
}
</style>
