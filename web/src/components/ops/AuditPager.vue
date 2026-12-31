<script setup lang="ts">
import { ChevronLeft, ChevronRight, ChevronsLeft } from 'lucide-vue-next'
import type { Move } from './AuditPage'

defineProps<{number:number; count:number; previous:number; more:boolean; loading:boolean; top?:boolean}>()
defineEmits<{ move:[direction:Move] }>()
</script>

<template>
  <div class="audit-pager" role="group" :aria-label="top?'审计翻页':'底部翻页'">
    <span :aria-live="top?'polite':undefined">第 <b>{{ number }}</b> 页 · 本页 {{ count }} 条</span>
    <button type="button" class="op-icon" aria-label="回到首页" title="回到本次查询的第一页"
      :disabled="loading || number===1" @click="$emit('move','first')"><ChevronsLeft :size="16"/></button>
    <button type="button" class="op-btn compact" aria-label="上一页" :disabled="loading || !previous"
      @click="$emit('move','previous')"><ChevronLeft :size="14"/><span>上一页</span></button>
    <button type="button" class="op-btn compact" aria-label="下一页" :disabled="loading || !more"
      @click="$emit('move','next')"><span>下一页</span><ChevronRight :size="14"/></button>
  </div>
</template>

<style scoped>
.audit-pager {display:flex;align-items:center;gap:6px;padding:10px 18px;border-top:1px solid var(--subline);color:var(--muted);font-size:12px}
.audit-pager>span {margin-right:auto;font-variant-numeric:tabular-nums}
.audit-pager b {color:var(--text)}
@container ops (max-width:480px) {
  .audit-pager {padding:9px 12px;gap:5px}
  .op-btn.compact {min-height:34px;padding:0 9px}
  .op-btn span {display:none}
}
</style>
