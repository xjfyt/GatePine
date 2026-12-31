<script setup lang="ts">
import { computed, watch } from 'vue'
import { ChevronLeft, ChevronRight } from 'lucide-vue-next'
import { pageSize } from './shared'
const props = defineProps<{ count:number }>()
const page = defineModel<number>({required:true})
const pages = computed(() => Math.max(1,Math.ceil(props.count/pageSize)))
watch(pages, count => { if(page.value>count) page.value=count }, {immediate:true})
const links=computed(()=>{
  const length=Math.min(5,pages.value)
  const first=Math.max(1,Math.min(page.value-2,pages.value-length+1))
  return Array.from({length},(_,i)=>first+i)
})
</script>
<template>
  <div v-if="pages > 1" class="op-pager" role="group" aria-label="翻页">
    <span aria-live="polite">{{ (page-1)*pageSize+1 }}–{{ Math.min(page*pageSize,count) }} / 共 {{ count }} 条</span>
    <button type="button" class="op-icon" aria-label="上一页" :disabled="page < 2" @click="page--"><ChevronLeft :size="15"/></button>
    <button v-for="num in links" :key="num" type="button" class="op-icon number" :aria-label="'第 '+num+' 页'"
      :aria-current="page===num?'page':undefined" @click="page=num">{{ num }}</button>
    <span class="position">{{ page }} / {{ pages }}</span>
    <button type="button" class="op-icon" aria-label="下一页" :disabled="page >= pages" @click="page++"><ChevronRight :size="15"/></button>
  </div>
</template>
<style scoped>
.op-pager {display:flex;align-items:center;justify-content:flex-end;gap:4px;padding:10px 16px;color:var(--muted);font-size:12px;border-top:1px solid var(--line)}
.op-pager>span:first-child {margin-right:auto}
.op-icon[aria-current] {background:var(--soft);color:var(--blue);font-weight:600}
.position {display:none}
@container ops (max-width:480px) {
  .op-pager {padding-inline:12px}
  .number {display:none}
  .position {display:block}
}
</style>
