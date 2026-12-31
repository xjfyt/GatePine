<script setup lang="ts">
import { computed, ref } from 'vue'
import { ChevronDown, ChevronRight, Network } from 'lucide-vue-next'
import type { GrpcMetrics } from '../../types'
import { compact, count, percent } from './display'
import { grpcLabel, type LogScope } from './logFilter'

const props = defineProps<{ grpc:GrpcMetrics }>()
defineEmits<{logs:[scope:LogScope]}>()
const expanded = ref(false)
const statuses = computed(() => props.grpc.statuses.filter(item => item.requests)
  .sort((a,b) => b.requests - a.requests))
const visible = computed(() => expanded.value ? statuses.value : statuses.value.slice(0,4))
</script>

<template>
  <section class="panel calls" aria-label="gRPC 调用">
    <header>
      <h2><Network :size="16" />gRPC 调用</h2>
      <span>启动至今</span>
    </header>
    <div class="summary">
      <button title="查看最近的 gRPC 调用" @click="$emit('logs',{grpcStatus:'all'})">
        全部调用 <b>{{ count(grpc.requests) }}</b><ChevronRight :size="13" />
      </button>
      <button title="查看最近失败的 gRPC 调用" :class="{failure:grpc.errors}" @click="$emit('logs',{grpcStatus:'all',status:'error'})">
        错误 <b>{{ count(grpc.errors) }}</b><ChevronRight :size="13" />
      </button>
      <span>错误率 <b>{{ percent(grpc.errors,grpc.requests) }}</b></span>
    </div>
    <div class="statuses">
      <button v-for="row in visible" :key="row.status" class="row"
              :title="grpcLabel(row.status) + ' · ' + count(row.requests) + ' 次 · 查看最近日志'"
              @click="$emit('logs',{grpcStatus:row.status})">
        <span>{{ grpcLabel(row.status) }}</span>
        <em aria-hidden="true"><i :class="{warning:row.status !== '0'}" :style="{width:100*row.requests/grpc.requests+'%'}" /></em>
        <b>{{ compact(row.requests) }}</b> <small>{{ percent(row.requests,grpc.requests) }}</small>
        <ChevronRight :size="13" />
      </button>
    </div>
    <button v-if="statuses.length > 4" class="more" :aria-expanded="expanded" @click="expanded = !expanded">
      {{ expanded ? '收起' : '全部 ' + statuses.length + ' 种状态' }}<ChevronDown :size="14" />
    </button>
  </section>
</template>

<style scoped>
.calls { min-width:0; container-type:inline-size; padding:18px 20px 14px; color:var(--muted); font-size:12px }
header,h2,.summary,.summary span,.summary button,.more { display:flex; align-items:center; gap:6px; flex-wrap:wrap }
header { justify-content:space-between; margin-bottom:10px }
h2 { font-size:15px; color:var(--text) }
h2 svg,.more,.summary button:hover,.row:hover span { color:var(--blue) }
.summary { gap:6px 14px; border-bottom:1px solid var(--subline); padding-bottom:10px; margin-bottom:5px }
.summary button { padding:2px 0; font-weight:400; color:var(--muted); gap:4px }
.summary span { margin-left:auto }
b { color:var(--text); font-size:13px; font-weight:600; overflow-wrap:anywhere }
.failure b { color:var(--danger) }
.statuses { max-height:210px; overflow:auto; scrollbar-width:thin; padding:4px; margin:-4px }
.row { display:grid; width:100%; padding:7px 0; grid-template-columns:148px minmax(2px,1fr) auto 62px 13px; gap:8px; text-align:right }
.row:hover { background:var(--hover) }
.row span { text-align:left; color:var(--text); overflow-wrap:anywhere }
.row svg,.summary svg { color:#93a9c9 }
small { color:var(--muted); font-size:12px }
em,i { height:6px; border-radius:9px; background:#eff4fa }
i { display:block; background:linear-gradient(90deg,#75b3fd,#387df2); min-width:2px }
i.warning { background:#efa25d }
.more { margin:4px auto 0; font-size:12px }
.more[aria-expanded=true] svg { transform:rotate(180deg) }
@container overview (max-width:850px) { .calls { padding-inline:14px } }
@container (width < 380px) {
  .row { grid-template-columns:minmax(0,1fr) auto 62px 13px; gap:5px }
  em { display:none }
  .summary span { margin-left:0 }
}
@container (width < 250px) {
  .row { grid-template-columns:minmax(0,1fr) auto 13px }
  small { display:none }
}
</style>
