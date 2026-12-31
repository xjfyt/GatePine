<script setup lang="ts">
import { ChevronDown, Puzzle } from 'lucide-vue-next'
import type { PluginMetrics } from '../../types'
import { count } from './display'
import type { LogScope } from './logFilter'

defineProps<{stats:PluginMetrics}>()
defineEmits<{logs:[scope:LogScope]}>()
</script>

<template>
  <section class="panel plugin" aria-label="插件运行">
    <details>
      <summary>
        <strong><Puzzle :size="16"/>插件运行</strong>
        <span>授权占用 <b>{{ count(stats.inFlight) }} / {{ count(stats.concurrencyLimit) }}</b></span>
        <span>报告占用 <b>{{ count(stats.reportPending) }} / {{ count(stats.reportCapacity) }}</b></span>
        <span v-if="stats.reportFailed" class="badge bad">报告失败 {{ count(stats.reportFailed) }}</span>
        <ChevronDown :size="16"/>
      </summary>
      <div class="totals">
        <div>
          <b>授权</b>
          <span>放行 {{ count(stats.allowed) }}</span>
          <button :disabled="!stats.denied" title="查看近期被拒绝的授权请求"
                  @click="$emit('logs',{reason:'plugin_denied'})">拒绝 {{ count(stats.denied) }}</button>
          <button :disabled="!stats.busy && !stats.unavailable" title="查看近期插件不可用的请求"
                  @click="$emit('logs',{reason:'plugin_unavailable'})">
            名额已满 {{ count(stats.busy) }} · 调用失败 {{ count(stats.unavailable) }}
          </button>
        </div>
        <div>
          <b>报告</b>
          <span>确认 {{ count(stats.reportAcknowledged) }}</span>
          <span>重试 {{ count(stats.reportRetries) }}</span>
          <span :class="{failed:stats.reportFailed}">失败 {{ count(stats.reportFailed) }}</span>
        </div>
        <p>统计涵盖进程启动后的全部插件。报告占用包含授权前预留、尚未结束的业务和待投递或确认的报告。</p>
      </div>
    </details>
  </section>
</template>

<style scoped>
.plugin { container:plugin / inline-size; font-size:12px; color:var(--muted) }
summary,strong,.totals > div { display:flex; align-items:center; flex-wrap:wrap; gap:6px 16px }
summary { padding:16px 20px; list-style:none; cursor:pointer }
summary::-webkit-details-marker { display:none }
summary:focus-visible { outline:2px solid var(--blue); outline-offset:-3px; border-radius:12px }
summary > svg { margin-left:auto }
details[open] summary > svg { transform:rotate(180deg) }
strong { color:var(--text); gap:7px; font-size:15px }
strong svg,button:enabled { color:var(--blue) }
button:disabled { opacity:1; cursor:default }
button:enabled:hover { text-decoration:underline; text-underline-offset:3px }
b { color:var(--text); font-weight:600 }
.totals { border-top:1px solid var(--subline); display:grid; gap:8px; padding:14px 20px }
.failed { color:var(--danger) }
@container plugin (width < 600px) {
  summary,.totals { padding:14px }
  summary { position:relative; column-gap:10px }
  summary > svg { position:absolute; top:16px; right:14px }
  strong { width:100% }
}
</style>
