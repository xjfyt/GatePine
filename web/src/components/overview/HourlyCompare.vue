<script setup lang="ts">
import { computed } from 'vue'
import { compareDays, comparisonHours, type Hour } from './Hourly'
import { bytes, count } from './display'

const props = defineProps<{rows:Hour[];retention:number;pending:boolean}>()
const days = computed(() => compareDays(props.rows))
const columns = [
  ['requests','请求',count],['errors','错误',count],
  ['bytesIn','入站',bytes],['bytesOut','出站',bytes],
] as const
const metrics = computed(() => {
  const totals = days.value?.totals
  if (!totals) return []
  return columns.map(([key,label,format]) => {
    const a = totals.latest[key], b = totals.previous[key]
    const delta = a-b
    return {label,latest:format(a),previous:format(b),
      difference:delta===0 ? '持平' : (delta>0 ? '+' : '−')+format(Math.abs(delta))}
  })
})
</script>

<template>
  <section class="comparison" aria-label="时段对比" aria-live="polite">
    <p v-if="retention<comparisonHours">当前保留 {{ retention }} 小时。对比两个已结束的 24 小时窗口至少需保留 {{ comparisonHours }} 小时，含当前小时。</p>
    <p v-else-if="!days">{{ pending ? '正在读取前一时段…' : '尚无可供对比的小时快照。' }}</p>
    <template v-else>
      <header>
        <h3>近 24 小时与前 24 小时</h3>
        <b>可比 {{ days.matched }} / 24 组</b>
        <span v-if="days.matched<24">缺口 {{ days.missing }} 组 · 部分覆盖 {{ days.partial }} 组</span>
      </header>
      <div class="dates">
        <span>UTC · 本期 {{ days.split }} 起</span>
        <span>前期 {{ days.start }} 起</span>
      </div>
      <table v-if="metrics.length" aria-label="可比小时合计">
        <thead><tr><th scope="col">指标</th><th scope="col">本期</th><th scope="col">前期</th><th scope="col">变化量</th></tr></thead>
        <tbody>
          <tr v-for="m in metrics" :key="m.label">
            <th scope="row">{{ m.label }}</th>
            <td>{{ m.latest }}</td><td>{{ m.previous }}</td><td>{{ m.difference }}</td>
          </tr>
        </tbody>
      </table>
      <p>{{ days.matched ? '只合计双方均完整的小时，不含当前小时。' : '没有双方均完整的小时，暂无法比较。' }}</p>
    </template>
  </section>
</template>

<style scoped>
.comparison { display:grid; gap:8px; padding:14px 18px; border:1px solid #d9e6fd; background:linear-gradient(110deg,#f4f8ff,white); border-radius:12px }
header,.dates { display:flex; align-items:center; flex-wrap:wrap; gap:5px 14px }
h3 { font-size:14px; color:var(--text) }
header b { color:var(--blue) }
table { table-layout:fixed; color:var(--text) }
th,td { text-align:right; padding:6px; background:transparent; overflow-wrap:anywhere }
th:first-child { text-align:left; padding-left:0; width:16% }
td:nth-child(2) { color:var(--blue); font-weight:600 }
@container overview (max-width:550px) {
  .comparison { padding:12px }
  header h3 { width:100% }
  .dates { display:grid; gap:2px }
  th,td { padding-inline:2px; font-size:12px }
}
</style>
