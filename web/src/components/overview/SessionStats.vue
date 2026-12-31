<script setup lang="ts">
import { Timer } from 'lucide-vue-next'
import type { SessionMetrics } from '../../types'
import { compact, count, sessionDuration } from './display'

defineProps<{ sessions:SessionMetrics[]; paired?:boolean }>()
</script>

<template>
  <section class="panel sessions" aria-label="会话时长">
    <header><h2><Timer :size="16" />会话时长</h2><span>按已结束会话计算</span></header>
    <table aria-label="各协议会话统计" :class="{single:paired && sessions.length === 1}">
      <thead>
        <tr><th>协议</th><th>活跃</th><th>已结束</th><th>平均</th><th>P95</th></tr>
      </thead>
      <tbody>
        <tr v-for="row in sessions" :key="row.protocol">
          <th scope="row"><i :class="{active:row.active}" />{{ row.protocol }}</th>
          <td data-label="活跃" :title="count(row.active)" :class="{current:row.active}">{{ compact(row.active) }}</td>
          <td data-label="已结束" :title="count(row.completed)">{{ compact(row.completed) }}</td>
          <td data-label="平均" :title="row.completed ? row.avgMs + ' ms' : '暂无已结束会话'">{{ sessionDuration(row.avgMs,row.completed) }}</td>
          <td data-label="P95" :title="row.completed ? row.p95Ms + ' ms' : '暂无已结束会话'">{{ sessionDuration(row.p95Ms,row.completed) }}</td>
        </tr>
      </tbody>
    </table>
    <footer v-if="sessions.some(row => row.protocol === 'WebSocket')">WebSocket 单列隧道时长，握手计入 HTTP 耗时。</footer>
  </section>
</template>

<style scoped>
.sessions { min-width:0; padding:18px 20px 14px; container-type:inline-size; color:var(--muted); font-size:12px }
header,h2 { display:flex; align-items:center; gap:6px }
header { justify-content:space-between; margin-bottom:12px; flex-wrap:wrap }
h2 { color:var(--text); font-size:15px }
h2 svg,.current { color:var(--blue) }
table { table-layout:fixed; color:var(--text) }
th,td { text-align:right; padding:9px 5px; overflow-wrap:anywhere }
th:first-child { text-align:left; width:100px }
thead th:first-child { border-radius:7px 0 0 7px }
thead th:last-child { border-radius:0 7px 7px 0 }
tbody th { color:var(--text); background:none; font-size:13px }
i { display:inline-block; margin-right:7px; height:6px; width:6px; border-radius:50%; background:#a3b4d1; vertical-align:2px }
i.active { background:var(--blue); box-shadow:0 0 0 3px var(--soft) }
footer { margin-top:8px; line-height:1.65 }
@container overview (max-width:850px) { .sessions { padding-inline:14px } }
@container (width >= 415px) {
  .single thead { display:none }
  .single,.single tbody { display:block }
  .single tr { display:grid; grid-template-columns:1fr 1fr; gap:10px }
  .single tr:hover { background:none }
  .single th { grid-column:1/-1; padding:0 2px }
  .single td { background:var(--hover); border-radius:8px; padding:12px; font-size:17px; font-weight:600; text-align:left }
  .single td::before { display:block; content:attr(data-label); font-size:12px; font-weight:400; color:var(--muted) }
}
@container (width < 415px) {
  thead { display:none }
  table,tbody { display:block }
  tr { display:grid; grid-template-columns:1fr 1fr 1.4fr 1.4fr; padding:8px 0; gap:5px }
  tbody th { grid-column:1/-1; padding:0 }
  td { font-size:12px; text-align:left; padding:0; font-weight:550 }
  td::before { display:block; content:attr(data-label); font-size:11px; font-weight:400; color:var(--muted); margin-bottom:3px }
}
@container (width < 252px) { tr { grid-template-columns:1fr 1fr } }
</style>
