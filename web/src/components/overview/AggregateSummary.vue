<script setup lang="ts">
import { GitMerge } from 'lucide-vue-next'
import type { AggregateMetrics } from '../../types'
import type { LogScope } from './logFilter'
import { count } from './display'

defineProps<{ stats:AggregateMetrics }>()
defineEmits<{ logs:[scope:LogScope] }>()
const labels = {
  ok:'成功', timeout:'超时', busy:'并发已满', unavailable:'无可用节点',
  upstream:'上游异常', invalid_json:'JSON 无效', too_large:'正文超限',
} satisfies Record<keyof AggregateMetrics['sources'],string>
</script>

<template>
  <section class="panel aggregate" aria-label="JSON 聚合">
    <header>
      <h2><GitMerge :size="16"/>JSON 聚合</h2>
      <span>当前名额与启动以来的父请求</span>
    </header>
    <dl>
      <div><dt>名额占用</dt><dd :class="{warn:stats.inUse>=stats.limit}">{{ count(stats.inUse) }} / {{ count(stats.limit) }}</dd></div>
      <div><dt>完整</dt><dd>{{ count(stats.complete) }}</dd></div>
      <div><dt>部分</dt><dd>
        <button v-if="stats.partial" type="button" aria-label="查看部分成功的聚合请求" @click="$emit('logs',{reason:'aggregate_partial'})">{{ count(stats.partial) }}</button>
        <template v-else>0</template>
      </dd></div>
      <div><dt>失败</dt><dd :class="{failed:stats.failed}">{{ count(stats.failed) }}</dd></div>
      <div><dt>其中名额已满</dt><dd>
        <button v-if="stats.rejected" type="button" aria-label="查看聚合名额已满的请求" @click="$emit('logs',{reason:'aggregate_busy'})">{{ count(stats.rejected) }}</button>
        <template v-else>0</template>
      </dd></div>
      <div><dt>取消</dt><dd>{{ count(stats.cancelled) }}</dd></div>
    </dl>
    <details>
      <summary>子请求统计</summary>
      <dl>
        <div v-for="(label,key) in labels" :key="key"><dt>{{ label }}</dt><dd>{{ count(stats.sources[key]) }}</dd></div>
      </dl>
      <p>父请求取消时，尚未完成的子请求不计入统计。部分成功仍返回 HTTP 200。</p>
    </details>
  </section>
</template>

<style scoped>
.aggregate { min-width:0;padding:16px 20px;font-size:12px;color:var(--muted);overflow-wrap:anywhere }
header,h2 { display:flex;align-items:center;gap:8px;flex-wrap:wrap }
header { justify-content:space-between }
h2 { font-size:15px;color:var(--text) }
svg,button,summary { color:var(--blue) }
button,summary { text-decoration:underline;text-underline-offset:3px;cursor:pointer }
dl { display:grid;grid-template-columns:repeat(auto-fit,minmax(min(100%,110px),1fr));gap:10px;margin:12px 0 }
dd { margin:2px 0 0;color:var(--text);font-size:16px;font-weight:600 }
dd button { font:inherit }
.failed { color:var(--danger) }
.warn { color:#995c14 }
details { padding-top:9px;border-top:1px solid var(--subline);line-height:1.7 }
summary { width:fit-content;min-height:24px }
details dd { font-size:14px }
@container overview (max-width:550px) {
  .aggregate { padding:14px }
  dl { grid-template-columns:repeat(2,minmax(0,1fr)) }
}
</style>
