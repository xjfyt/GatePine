<script setup lang="ts">
defineProps<{ primary: string, canary: string, percent: number, compact?: boolean }>()
</script>

<template>
  <div class="net-split" :class="{ compact }">
    <div class="track" aria-hidden="true"><div :style="{ width: percent + '%' }"/></div>
    <div class="source">
      <span>主服务</span><strong :title="primary">{{ primary }}</strong><b>{{ 100 - percent }}%</b>
    </div>
    <div class="source rollout">
      <span>灰度服务</span><strong :title="canary">{{ canary }}</strong><b>{{ percent }}%</b>
    </div>
  </div>
</template>

<style scoped>
.net-split{display:grid;gap:7px;min-width:0;font-size:12px;line-height:1.4;font-variant-numeric:tabular-nums;--lane:#2b65ed}
.track{display:flex;justify-content:flex-end;height:6px;overflow:hidden;background:var(--lane);border-radius:5px}
.track div,.rollout{--lane:#008779}
.track div{background:var(--lane)}
.source{display:grid;align-items:baseline;grid-template-columns:60px minmax(0,1fr) auto;gap:6px}
.source span{color:var(--net-muted)}
.source span::before{content:"";display:inline-block;width:6px;height:6px;margin:0 5px 1px 0;border-radius:50%;background:var(--lane)}
.source b{color:var(--lane);font-weight:650}
.source strong{overflow-wrap:anywhere;color:var(--text);font-weight:550}
.compact{gap:4px}
.compact .source{grid-template-columns:7px minmax(0,1fr) auto}
.compact span{font-size:0}
.compact .track{display:none}
.compact strong{white-space:nowrap;overflow:hidden;text-overflow:ellipsis}
.compact .rollout strong{color:var(--lane)}
</style>
