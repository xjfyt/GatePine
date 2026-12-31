<script setup lang="ts">
import type { AggregateSource } from '../../types'
import type { SourceAccess } from '../simulation/samples'

defineProps<{ value:{ timeoutMs?:number; sources:Array<AggregateSource & {access?:SourceAccess}> } }>()
const labels = {allow:'来源允许', deny:'来源拒绝', unknown:'来源未知'}
</script>

<template>
  <section aria-label="聚合来源" class="origins">
    <strong>并行读取 · 总时限 {{ value.timeoutMs ?? 1000 }} 毫秒</strong>
    <ul>
      <li v-for="s in value.sources" :key="s.name">
        <b>{{ s.name }}</b>
        <span>{{ s.required === false ? '可选' : '必需' }}</span>
        <span v-if="s.access" class="badge" :class="{ok:s.access==='allow',bad:s.access==='deny',warn:s.access==='unknown'}">{{ labels[s.access] }}</span>
        <code>{{ s.serviceId }} · {{ s.path }}</code>
      </li>
    </ul>
    <p v-if="value.sources.some(s => s.access)">来源判断只反映各服务的 IP 规则。可选服务也必须允许访问，否则整次请求会被拒绝。</p>
  </section>
</template>

<style scoped>
.origins { width:100%;min-width:0;overflow-wrap:anywhere;font-size:12px;line-height:1.6;color:var(--muted) }
strong,b { color:var(--navy) }
ul { list-style:none;padding:0;margin:4px 0 }
li { display:flex;flex-wrap:wrap;align-items:center;gap:3px 8px;padding:6px 0;border-top:1px solid var(--line) }
code { flex:1 1 160px;color:var(--text);min-width:0 }
</style>
